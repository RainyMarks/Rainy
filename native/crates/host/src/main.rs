//! The Rainy Host: everything that runs where the user's files are (Windows, WSL or an SSH server) — the agent, the
//! editor services, runs and terminals — served to the interface over one loopback HTTP server.

mod activity;
mod agent;
mod control;
// The crash reports Rainy writes too, from the one file (it needs nothing but std and windows-sys); the Host uses
// part of it.
#[allow(dead_code)]
#[path = "../../carrier/src/crash.rs"]
mod crash;
mod credentials;
mod env;
mod error;
mod experiments;
mod git;
mod headless;
mod ide;
mod locale;
mod map;
mod network;
mod paths;
mod pdfjs;
mod process;
mod projects;
mod registry;
mod rpc;
mod runtime;
mod search;
mod serve;
mod server;
mod settings;
mod store;
mod sysinfo;
mod text;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::activity::Activity;
use crate::control::ControlInput;
use crate::env::HostEnv;
use crate::error::HostError;
use crate::network::Network;
use crate::projects::Projects;
use crate::registry::Registry;
use crate::rpc::RpcHub;
use crate::runtime::Runtime;
use crate::server::HostServer;
use crate::settings::Settings;

/// Diagnostics go to stderr; stdout belongs to the control channel.
struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) && record.target().starts_with("rainy_host") {
            eprintln!("[host] {}", record.args());
        }
    }

    fn flush(&self) {}
}

/// Everything the modules share.
pub struct Host {
    pub env: HostEnv,
    pub settings: Arc<Settings>,
    pub network: Arc<Network>,
    pub projects: Arc<Projects>,
    pub registry: Arc<Registry>,
    pub activity: Arc<Activity>,
    pub rpc: Arc<RpcHub>,
    pub server: Arc<HostServer>,
    pub runtime: Arc<Runtime>,
    pub control: ControlInput,
    pub ide: std::sync::OnceLock<Arc<ide::Ide>>,
    pub maps: Arc<map::ProjectMaps>,
    pub sysinfo: Arc<sysinfo::SysInfo>,
    pub experiments: Arc<experiments::Experiments>,
}

fn main() {
    let max_level = if std::env::var_os("RAINY_HOST_DEBUG").is_some() {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Info
    };
    let _ = log::set_logger(&StderrLog).map(|()| log::set_max_level(max_level));
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    if let Err(error) = runtime.block_on(start()) {
        log::error!("{error:#}");
        control::send(json!({ "type": "fatal", "message": format!("{error:#}") }));
        std::process::exit(1);
    }
}

async fn start() -> Result<()> {
    let env = HostEnv::read()?;
    // A panic leaves a report in the Host's home and, through stderr, in Rainy's host.log, which reaches it from
    // WSL and over SSH too.
    crash::install(env.home.join(crash::FOLDER), "host", env.version, true);
    // Replies to the Host's own requests can arrive while it is still starting.
    let (control, mut commands) = ControlInput::start();
    if std::env::var("RAINY_MCP_SERVE").as_deref() == Ok("1") {
        return serve_mcp(env, control, commands).await;
    }
    if std::env::var("RAINY_RUN").as_deref() == Ok("1") {
        return serve_run(env, control, commands).await;
    }
    store::create_private_dir(&env.home).context("The Host home cannot be created")?;
    store::create_private_dir(&env.tmp).context("The Host's temporary folder cannot be created")?;

    let seal = credential_key(&control).await?.map(|bytes| credentials::Seal::new(&bytes)).transpose()?;
    let settings = Arc::new(Settings::load(&env.home, seal)?);
    locale::set(&settings.locale());

    let network = Arc::new(Network::new(env.windows, system_proxy(&control)));
    network.configure(settings.get().proxy);

    let projects = Arc::new(Projects::load(env.home.join("projects.json"))?);
    let registry = Arc::new(Registry::new(env.carrier_state_root.clone(), env.target_id.clone()));
    let activity = Arc::new(Activity::default());
    let rpc = Arc::new(RpcHub::default());
    let (info_env, label) = (env.clone(), env.target_label.clone().unwrap_or_else(|| env.kind().to_owned()));
    let server = HostServer::new(env.renderer_root(), move || {
        vec![
            ("__RAINY_AGENT__".to_owned(), json!({ "name": "Rainy", "version": info_env.version, "environment": info_env.kind(), "label": label })),
        ]
    });
    let runtime = Runtime::new(env.clone(), projects.clone(), registry.clone(), activity.clone())?;
    {
        let settings_for_trust = settings.clone();
        runtime.set_trust_check(move |workspace_id, path| settings_for_trust.is_workspace_trusted(workspace_id, path));
    }
    let maps = Arc::new(map::ProjectMaps::new(projects.clone(), env.home.join("maps")));
    let sysinfo = Arc::new(sysinfo::SysInfo::new());
    let experiments = Arc::new(experiments::Experiments::open(&env.home));
    let host = Arc::new(Host { env: env.clone(), settings, network, projects, registry, activity, rpc, server, runtime, control, ide: std::sync::OnceLock::new(), maps, sysinfo, experiments });
    let _ = host.ide.set(ide::Ide::new(&host));

    register(&host);
    let agent = agent::service::Agent::start(&host, preview_access(&host)).await?;
    host.server.listen(env.port).await?;

    let ready = json!({ "type": "ready", "protocol": 1, "url": host.server.launch_url(), "pid": std::process::id(), "home": env.home });
    if let Ok(file) = std::env::var("RAINY_READY_FILE") {
        let _ = store::write_atomic(std::path::Path::new(&file), ready.to_string().as_bytes());
    }
    control::send(ready);
    log::info!("ready on 127.0.0.1:{}", host.server.port());

    // Register existing projects in the background after signaling ready so startup latency stays minimal.
    // A project the registry refuses (the same folder recorded for another target, as with two SSH aliases of one
    // server) stays usable here; only its cross-target identity is missing.
    {
        let projects = host.projects.clone();
        let registry = host.registry.clone();
        tokio::spawn(async move {
            for project in projects.list() {
                if let Err(error) = registry.get_or_register(&project.id, &project.path, &project.title).await {
                    log::warn!("Project {} is not registered for this execution target: {}", project.path, error.message);
                }
            }
        });
    }

    let detached = std::env::var("RAINY_DETACHED").as_deref() == Ok("1");
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    loop {
        #[cfg(unix)]
        let term = async {
            match sigterm.as_mut() {
                Some(sig) => {
                    sig.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        #[cfg(not(unix))]
        let term = std::future::pending::<()>();

        tokio::select! {
            command = commands.recv() => match command {
                Some(command) => {
                    if command.get("type").and_then(Value::as_str) == Some("stop") {
                        break;
                    }
                    serve_command(&host, command);
                }
                None if detached => std::future::pending::<()>().await,
                None => break,
            },
            _ = tokio::signal::ctrl_c() => break,
            _ = term => break,
        }
    }
    agent.close().await;
    stop(&host).await;
    Ok(())
}

/// The key API keys are encrypted with, which the carrier keeps with Windows data protection; none when Windows
/// cannot keep it or no carrier answers for keys.
async fn credential_key(control: &ControlInput) -> Result<Option<Vec<u8>>> {
    if std::env::var("RAINY_CARRIER_CREDENTIALS").as_deref() != Ok("1") {
        return Ok(None);
    }
    let reply = control.ask(control::request("credential-key", Value::Null), Duration::from_secs(30)).await?;
    match reply.get("key") {
        Some(Value::String(key)) => {
            use base64::Engine as _;
            Ok(Some(base64::engine::general_purpose::STANDARD.decode(key).context("The carrier sent an invalid credential key")?))
        }
        Some(Value::Null) => Ok(None),
        _ => anyhow::bail!("The carrier sent an invalid credential key"),
    }
}

/// The Windows carrier answers which proxy the system uses for each address; without it, the environment decides.
fn system_proxy(control: &ControlInput) -> Option<network::SystemProxy> {
    (std::env::var("RAINY_CARRIER_PROXY").as_deref() == Ok("1")).then(|| {
        let control = control.clone();
        let ask: network::SystemProxy = Arc::new(move |url: String| {
            let control = control.clone();
            Box::pin(async move {
                let reply = control.ask(control::request("system-proxy", json!({ "url": url })), Duration::from_secs(5)).await?;
                match reply.get("url") {
                    Some(Value::String(url)) => Ok(Some(url.clone())),
                    Some(Value::Null) => Ok(None),
                    _ => Err(anyhow::anyhow!("The carrier sent an invalid system proxy")),
                }
            })
        });
        ask
    })
}

/// Rainy as an MCP server for another agent ([`serve`]): no loopback server, no project registration, and nothing
/// written to the Host home; the client's messages arrive as control lines.
async fn serve_mcp(env: HostEnv, control: ControlInput, commands: tokio::sync::mpsc::UnboundedReceiver<control::Command>) -> Result<()> {
    store::create_private_dir(&env.tmp).context("The Host's temporary folder cannot be created")?;
    let key = credential_key(&control).await?;
    if env.home.join("settings.json").is_file() {
        let settings = Settings::load(&env.home, key.as_deref().map(credentials::Seal::new).transpose()?)?;
        locale::set(&settings.locale());
    }
    let network = Arc::new(Network::new(env.windows, system_proxy(&control)));
    let projects = Arc::new(Projects::load(env.tmp.join("projects.json"))?);
    let registry = Arc::new(Registry::new(env.tmp.join("carrier-state"), env.target_id.clone()));
    let runtime = Runtime::new(env.clone(), projects, registry, Arc::new(Activity::default()))?;
    log::info!("serving MCP for another agent");
    serve::Serve::new(env.clone(), key, network, runtime).run(commands).await;
    let _ = std::fs::remove_dir_all(&env.tmp);
    Ok(())
}

/// One headless agent call for another program ([`headless`], `--rainy-run`): like [`serve_mcp`], nothing but the
/// call's transcript is written to the Host home, and the temporary folder goes when the call is answered.
async fn serve_run(env: HostEnv, control: ControlInput, commands: tokio::sync::mpsc::UnboundedReceiver<control::Command>) -> Result<()> {
    store::create_private_dir(&env.tmp).context("The Host's temporary folder cannot be created")?;
    let key = credential_key(&control).await?;
    let network = Arc::new(Network::new(env.windows, system_proxy(&control)));
    let projects = Arc::new(Projects::load(env.tmp.join("projects.json"))?);
    let registry = Arc::new(Registry::new(env.tmp.join("carrier-state"), env.target_id.clone()));
    let runtime = Runtime::new(env.clone(), projects, registry, Arc::new(Activity::default()))?;
    log::info!("running one headless call");
    headless::Headless::new(env.clone(), key, network, runtime).serve(commands).await;
    let _ = std::fs::remove_dir_all(&env.tmp);
    // The carrier keeps stdin open for the Host's own requests, and the runtime would wait for the blocked read of it
    // when it shuts down; the answer is written, so the call ends here.
    std::process::exit(0)
}

/// The carrier shows the agent's preview window when it says so; a page may take a while to load, so a command
/// waits up to a minute.
fn preview_access(host: &Arc<Host>) -> Option<agent::tools::browser::Preview> {
    if std::env::var("RAINY_CARRIER_PREVIEW").as_deref() != Ok("1") {
        return None;
    }
    let control = host.control.clone();
    Some(Arc::new(move |command: Value| {
        let control = control.clone();
        Box::pin(async move {
            let reply = control.ask(control::request("preview", json!({ "command": command })), Duration::from_secs(60)).await.map_err(|error| error.to_string())?;
            match reply.get("answer") {
                Some(answer @ Value::Object(_)) => Ok(answer.clone()),
                _ => Err("The carrier sent an invalid preview answer".to_owned()),
            }
        })
    }))
}

/// Answer one carrier command: `inspect-activity` is the only one besides `stop`.
fn serve_command(host: &Arc<Host>, command: control::Command) {
    let Some(id) = command.get("id").and_then(Value::as_str) else { return };
    if command.get("type").and_then(Value::as_str) == Some("inspect-activity") {
        let mode = command.get("mode").and_then(Value::as_str).unwrap_or("observe");
        control::send(json!({ "type": "activity", "id": id, "active": host.activity.inspect(mode) }));
    }
}

async fn stop(host: &Arc<Host>) {
    host.rpc.close();
    host.maps.close();
    if let Some(ide) = host.ide.get() {
        let _ = tokio::time::timeout(Duration::from_secs(10), ide.close()).await;
    }
    let _ = std::fs::remove_dir_all(&host.env.tmp);
}

fn register(host: &Arc<Host>) {
    let rpc = &host.rpc;
    {
        let host = host.clone();
        rpc.register("app.info", move |_| {
            let env = host.env.clone();
            async move {
                Ok(json!({
                    "name": "Rainy", "version": env.version, "environment": env.kind(), "executionTargetId": env.target_id,
                    "platform": env.platform(), "home": env.home, "node": "",
                }))
            }
        });
    }
    {
        let host = host.clone();
        rpc.register("prefs.get", move |_| {
            let prefs = host.settings.prefs();
            async move { Ok(prefs) }
        });
    }
    {
        let host = host.clone();
        rpc.register("prefs.set", move |params| {
            let host = host.clone();
            async move {
                let Value::Object(change) = params else { return Err(HostError::invalid("Preferences must be an object")) };
                let prefs = host.settings.set_prefs(change)?;
                locale::set(&host.settings.locale());
                host.rpc.emit("prefs.changed", &prefs);
                Ok(prefs)
            }
        });
    }
    {
        let host = host.clone();
        rpc.register("ide", move |params| {
            let host = host.clone();
            async move {
                let ide = host.ide.get().cloned().ok_or_else(|| HostError::other(locale::l("编辑器服务尚未就绪。", "The editor services are not ready.")))?;
                ide.handle(&host, params).await
            }
        });
    }
    {
        let host = host.clone();
        rpc.register("ide.registerOfficePdf", move |params| {
            let host = host.clone();
            async move {
                let ide = host.ide.get().cloned().ok_or_else(|| HostError::other(locale::l("编辑器服务尚未就绪。", "The editor services are not ready.")))?;
                host.activity.assert_can_start()?;
                let path = params["path"].as_str().ok_or_else(|| HostError::invalid("path is required"))?.to_owned();
                let delete_after_read = params["deleteAfterRead"].as_bool().unwrap_or(true);
                let store = ide.office_pdf.clone();
                tokio::task::spawn_blocking(move || store.register(&path, delete_after_read))
                    .await
                    .map_err(|_| HostError::other("Office PDF registration stopped."))?
            }
        });
    }
    {
        let host = host.clone();
        rpc.register("runtime", move |params| {
            let host = host.clone();
            async move { host.runtime.handle(params).await }
        });
    }
    {
        let maps = host.maps.clone();
        rpc.register("map.get", move |params| {
            let maps = maps.clone();
            async move {
                let workspace_id = params["workspaceId"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| HostError::invalid("workspaceId is required"))?.to_owned();
                maps.get(&workspace_id, params["refresh"] == true).await
            }
        });
        let maps = host.maps.clone();
        rpc.register("map.relations", move |params| {
            let maps = maps.clone();
            async move {
                let workspace_id = params["workspaceId"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| HostError::invalid("workspaceId is required"))?.to_owned();
                let path = params["path"].as_str().filter(|path| !path.is_empty()).ok_or_else(|| HostError::invalid("path is required"))?.to_owned();
                maps.relations(&workspace_id, &path).await
            }
        });
    }
    {
        let search = Arc::new(search::TextSearch::new(host.projects.clone()));
        for method in ["search.text", "search.replace"] {
            let search = search.clone();
            rpc.register(method, move |params| {
                let search = search.clone();
                async move {
                    tokio::task::spawn_blocking(move || if method == "search.text" { search.search(&params) } else { search.replace(&params) })
                        .await
                        .map_err(|error| HostError::other(error.to_string()))?
                }
            });
        }
    }
    {
        let host = host.clone();
        rpc.register("host.metrics", move |params| {
            let host = host.clone();
            async move {
                let mut watch_paths: Vec<String> = params
                    .get("watchPaths")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                if watch_paths.is_empty() && let Some(first) = host.projects.list().first() {
                    watch_paths.push(first.path.clone());
                }
                let include_gpu_processes = params.get("includeGpuProcesses").and_then(Value::as_bool).unwrap_or(false);
                let metrics = host.sysinfo.collect(&host.env, watch_paths, include_gpu_processes).await;
                Ok(serde_json::to_value(metrics)?)
            }
        });
    }
    {
        let host = host.clone();
        rpc.register("host.ports", move |_| {
            let host = host.clone();
            async move {
                let ports = host.sysinfo.listening_ports(host.server.port()).await;
                Ok(serde_json::to_value(ports)?)
            }
        });
    }
    {
        let experiments = host.experiments.clone();
        rpc.register("experiments.list", move |_| {
            let experiments = experiments.clone();
            async move {
                let result = tokio::task::spawn_blocking(move || experiments.list())
                    .await
                    .map_err(|error| HostError::other(error.to_string()))??;
                Ok(serde_json::to_value(result)?)
            }
        });
    }
    {
        let experiments = host.experiments.clone();
        rpc.register("experiments.start", move |params| {
            let experiments = experiments.clone();
            async move {
                let parsed: rainy_protocol::experiments::ExperimentStartParams =
                    serde_json::from_value(params).map_err(|error| HostError::invalid(format!("Invalid experiment start request: {error}")))?;
                let record = tokio::task::spawn_blocking(move || experiments.start(parsed))
                    .await
                    .map_err(|error| HostError::other(error.to_string()))??;
                Ok(serde_json::to_value(record)?)
            }
        });
    }
    {
        let experiments = host.experiments.clone();
        rpc.register("experiments.stop", move |params| {
            let experiments = experiments.clone();
            async move {
                let id = params["id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| HostError::invalid("id is required"))?.to_owned();
                let force = params["force"].as_bool().unwrap_or(false);
                let record = tokio::task::spawn_blocking(move || experiments.stop(&id, force))
                    .await
                    .map_err(|error| HostError::other(error.to_string()))??;
                Ok(serde_json::to_value(record)?)
            }
        });
    }
    {
        let experiments = host.experiments.clone();
        rpc.register("experiments.remove", move |params| {
            let experiments = experiments.clone();
            async move {
                let id = params["id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| HostError::invalid("id is required"))?.to_owned();
                let id_copy = id.clone();
                let removed = tokio::task::spawn_blocking(move || experiments.remove(&id_copy))
                    .await
                    .map_err(|error| HostError::other(error.to_string()))??;
                Ok(json!({ "id": id, "removed": removed }))
            }
        });
    }
    {
        let experiments = host.experiments.clone();
        rpc.register("experiments.tail", move |params| {
            let experiments = experiments.clone();
            async move {
                let id = params["id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| HostError::invalid("id is required"))?.to_owned();
                let offset = params["offset"].as_u64();
                let max_bytes = params["maxBytes"].as_u64();
                let result = tokio::task::spawn_blocking(move || experiments.tail(&id, offset, max_bytes))
                    .await
                    .map_err(|error| HostError::other(error.to_string()))??;
                Ok(serde_json::to_value(result)?)
            }
        });
    }
    {
        let host_socket = host.rpc.clone();
        host.server.socket("/rpc", Arc::new(move |socket, _| Box::pin(host_socket.clone().serve(socket))));
    }
    pdfjs::install(&host.server, &host.env.resources);
    {
        let icon = host.env.resources.join("icon.png");
        host.server.route(
            "/rainy/icon.png",
            Arc::new(move |_, _| {
                let icon = icon.clone();
                Box::pin(async move {
                    match tokio::fs::read(&icon).await {
                        Ok(bytes) => {
                            let mut response = axum::response::Response::new(axum::body::Body::from(bytes));
                            let headers = response.headers_mut();
                            headers.insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static("image/png"));
                            headers.insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("private, max-age=86400"));
                            response
                        }
                        Err(_) => server::empty(StatusCode::NOT_FOUND),
                    }
                })
            }),
        );
    }
}
