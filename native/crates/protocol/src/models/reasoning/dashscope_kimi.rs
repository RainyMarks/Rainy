//! Model Studio can host a model itself or route it to the vendor. The prefix is
//! significant on this gateway even when both deployments share the same base id.

use super::*;

fn deployment(profile: &Profile<'_>) -> Option<Family> {
    use Control::{DashScope, Effort};
    let model = profile.model.trim().to_ascii_lowercase();
    Some(match model.as_str() {
        "kimi-k3.1-pro" => graded(&[OFF, LOW, MEDIUM, HIGH, MAX], Max, Effort),
        "kimi-k3" => graded(NONE_LOW_HIGH_MAX, Max, Effort),
        "kimi/kimi-k3" | "kimi/kimi-k3.1-pro" | "kimi/kimi-k3.1-pro-highspeed" => graded(&[MAX], Max, Effort),
        "kimi-k2.5" | "kimi-k2.6" | "siliconflow/deepseek-v3.2" | "siliconflow/deepseek-v3.1-terminus"
        | "vanchin/deepseek-v3.2-think" | "vanchin/deepseek-v3.1-terminus" => graded(TOGGLE, Off, DashScope),
        "kimi/kimi-k2.5" | "kimi/kimi-k2.6" | "antdigital/ling-3.1-flash" | "antdigital/ling-3.2-air"
        | "xing/xing4.1-preview" => graded(TOGGLE, High, DashScope),
        // Model Studio caps even Step 5 at high. Use StepFun's recommendation when no effort is selected.
        "stepfun/step-5" => graded(LOW_TO_HIGH, High, DashScope),
        "stepfun/step-5-preview" | "stepfun/step-3.7-flash" => graded(LOW_TO_HIGH, Medium, DashScope),
        "glm-5.4" | "glm-5.3" | "glm-5.3-prime" => graded(LOW_HIGH_MAX, Max, Effort),
        "glm-5.2" | "glm-5.2-fast-preview" | "deepseek-v4-pro" => {
            let default = if profile.api == Api::Anthropic { Max } else { High };
            graded(NONE_HIGH_MAX, default, Effort)
        }
        // The Chat gateway maps xhigh to max, but the GLM-5.1/5 model cards reject literal max.
        "glm-5.1" | "glm-5" if profile.api == Api::Completions => graded(&[OFF, HIGH, XHIGH], High, DashScope),
        _ => return None,
    })
}

pub(super) fn family(id: &str, profile: &Profile<'_>, service: Service) -> Option<Family> {
    use Control::{DashScope, Effort, Thinking};
    if service == Service::DashScope && let Some(model) = deployment(profile) {
        return Some(model);
    }
    // Kimi Code uses short IDs. On older IDs "off" silently routes to a different model.
    if service == Service::Moonshot && profile.base_url.split(['?', '#']).next().unwrap_or_default().split('/').any(|part| part == "coding") {
        match id {
            "k3.2-flash" | "k3.1-pro" | "k3.1-pro-highspeed" | "k3" | "k3-256k" => return Some(graded(LOW_HIGH_MAX, High, Effort)),
            "kimi-for-coding" => return Some(graded(LOW_HIGH_MAX, Max, Effort)),
            "kimi-for-coding-highspeed" => return Some(FIXED),
            _ => {}
        }
    }
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| id.starts_with(prefix));
    // The Messages gateway accepts output_config.effort without a token budget.
    let qwen_effort = if profile.api == Api::Anthropic && service == Service::DashScope { Effort } else { DashScope };
    Some(if starts(&["kimi-k3.2-flash"]) {
        graded(LOW_TO_MAX, Max, Effort)
    } else if starts(&["kimi-k3"]) {
        graded(LOW_HIGH_MAX, Max, Effort)
    } else if starts(&["kimi-k2.6", "kimi-k2.5"]) {
        graded(TOGGLE, High, if service == Service::Local { Control::KimiTemplate } else { Thinking { keep: false } })
    } else if starts(&["kimi-k2.7", "kimi-k2-thinking", "kimi-thinking-preview"]) {
        FIXED
    } else if starts(&["kimi-k2", "kimi-latest", "moonshot-v1"]) {
        PLAIN
    } else if starts(&["qwen4-", "qwen-4-"]) {
        graded(&[OFF, LOW, HIGH, XHIGH], High, qwen_effort)
    } else if starts(&["qwen3.8", "qwen-3.8"]) || (id == "qwen3.6-flash" && profile.api == Api::Completions) {
        // The 2.4T chat template is thinking-only. The Responses API explicitly accepts effort=none.
        let forced = id.contains("2.4t") && !(service == Service::DashScope && profile.api == Api::Responses);
        graded(if forced { QWEN_EFFORTS_ON } else { QWEN_EFFORTS }, XHigh, qwen_effort)
    } else if starts(&["qwen3.7-max-preview", "qwen3.7-max-2026-05-17"]) {
        graded(QWEN_BUDGETS_ON, High, DashScope)
    } else if starts(&["qwen3-coder", "qwen-coder", "qwen-max", "qwen-long", "qwen-vl", "qwen2"]) || (id.starts_with("qwen3-") && id.contains("-instruct")) {
        PLAIN
    } else if starts(&["qwq", "qvq"]) || (id.starts_with("qwen3-") && id.contains("-thinking")) {
        FIXED
    } else if starts(&["qwen3.5", "qwen3.6", "qwen3.7", "qwen3-"]) {
        graded(QWEN_BUDGETS, High, DashScope)
    } else if starts(&["qwen-plus", "qwen-flash", "qwen-turbo"]) {
        graded(QWEN_BUDGETS, Off, DashScope)
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALI: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
    const KIMI: &str = "https://api.moonshot.cn/v1";

    fn get(base_url: &str, api: Api, model: &str) -> Reasoning {
        reasoning(&Profile { api, base_url, provider: "custom", model, thinking_format: None, local: false, reasoning: false })
    }

    fn chat(model: &str) -> Reasoning {
        get(ALI, Api::Completions, model)
    }

    #[test]
    fn kimi_code_keeps_the_requested_model() {
        for api in [Api::Completions, Api::Responses, Api::Anthropic] {
            let coding = |id| get("https://api.kimi.com/coding/v1", api, id);
            for model in ["k3.2-flash", "k3.1-pro", "k3.1-pro-highspeed", "k3", "k3-256k"] {
                let code = coding(model);
                assert_eq!(code.levels, LOW_HIGH_MAX);
                assert_eq!(code.default, Some(High));
                assert_eq!(code.resolve(Off), Some(Low));
            }
            assert_eq!(coding("kimi-for-coding").default, Some(Max));
            assert!(coding("kimi-for-coding-highspeed").always);
            assert_ne!(get(KIMI, api, "k3.2-flash").levels, LOW_HIGH_MAX);
        }
    }

    #[test]
    fn kimi_distinguishes_model_version_and_hosting_route() {
        for api in [Api::Completions, Api::Responses, Api::Anthropic] {
            let flash = get(KIMI, api, "kimi-k3.2-flash");
            let control = if api == Api::Responses { Control::ResponsesEffort } else { Control::Effort };
            assert_eq!((flash.levels, flash.default, flash.control), (LOW_TO_MAX, Some(Max), control));
            assert_eq!(get(KIMI, api, "kimi-k3.1-pro-highspeed").levels, LOW_HIGH_MAX);
            let hosted = get(ALI, api, "kimi-k3.1-pro");
            assert_eq!(hosted.levels, &[OFF, LOW, MEDIUM, HIGH, MAX]);
            assert_eq!(hosted.default, Some(Max));
            assert_eq!(hosted.control, if api == Api::Completions { Control::DashScope } else { Control::Effort });
        }
        let direct = get(ALI, Api::Completions, "Kimi/Kimi-K3.1-Pro");
        assert_eq!(direct.levels, &[MAX]);
        assert!(!direct.adjustable());
        assert_eq!(get("https://openrouter.ai/api/v1", Api::Completions, "kimi/kimi-k3.1-pro").levels, LOW_HIGH_MAX);
        assert_eq!(get(ALI, Api::Completions, "kimi-k3").levels, NONE_LOW_HIGH_MAX);
        assert_eq!(get(ALI, Api::Completions, "kimi-k2.6").default, Some(Off));
        assert_eq!(get(ALI, Api::Completions, "kimi/kimi-k2.6").default, Some(High));
        assert_eq!(get("http://localhost:8000/v1", Api::Completions, "moonshotai/Kimi-K2.5").control, Control::KimiTemplate);
        assert!(get(ALI, Api::Completions, "kimi-k2.7-code").always);
    }

    #[test]
    fn qwen_snapshot_and_protocol_decide_the_wire_value() {
        for model in ["qwen4-max", "qwen4-35b-a3b"] {
            let qwen = chat(model);
            assert_eq!(qwen.levels, &[OFF, LOW, HIGH, XHIGH]);
            assert_eq!(qwen.default, Some(High));
            assert_eq!(qwen.resolve(Medium), Some(High));
            assert_eq!(qwen.resolve(Max), Some(XHigh));
        }
        assert_eq!(chat("qwen3.6-flash").levels, QWEN_EFFORTS);
        assert_eq!(chat("qwen3.6-plus").wire(Medium), Some(Wire::Budget(16_384)));
        assert_eq!(chat("qwen3.7-max-2026-05-17").wire(Off), None);
        for date in ["2026-05-20", "2026-06-08"] {
            assert_eq!(chat(&format!("qwen3.7-max-{date}")).wire(Off), Some(Wire::Off));
        }
        let large = "qwen3.8-2.4t-a95b";
        assert_eq!(chat(large).wire(Off), None);
        assert_eq!(get(ALI, Api::Responses, large).wire(Off), Some(Wire::Off));
        assert_eq!(chat("Qwen/Qwen3-235B-A22B-Instruct-2507"), Reasoning::NONE);
        assert!(chat("Qwen/Qwen3-30B-A3B-Thinking-2507").always);
    }

    #[test]
    fn dashscope_caps_and_defaults_apply_only_on_the_gateway() {
        for model in ["stepfun/step-5", "stepfun/step-5-preview", "stepfun/step-3.7-flash"] {
            assert_eq!(chat(model).levels, LOW_TO_HIGH);
        }
        for model in ["antdigital/Ling-3.1-flash", "antdigital/ling-3.2-air", "Xing/Xing4.1-Preview"] {
            let found = chat(model);
            assert_eq!((found.levels, found.control, found.default), (TOGGLE, Control::DashScope, Some(High)));
        }
        for model in ["deepseek-v4-pro", "glm-5.2"] {
            assert_eq!(chat(model).levels, NONE_HIGH_MAX);
            assert_eq!(chat(model).default, Some(High));
            assert_eq!(get(ALI, Api::Anthropic, model).default, Some(Max));
        }
        assert_eq!(chat("deepseek-v4-pro-0813").resolve(XHigh), Some(High));
        assert_eq!(get(ALI, Api::Responses, "deepseek-v4-pro-0813").resolve(XHigh), Some(Max));
        assert_eq!(chat("siliconflow/deepseek-v3.2").default, Some(Off));
    }
}
