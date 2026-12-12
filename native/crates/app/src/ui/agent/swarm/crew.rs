//! One picture of a swarm for the pane, whichever kind it is: Rainy's own (`/swarm`: a coordinator chat and its
//! worker chats talking over one board) or the team an external agent runs (an Antigravity swarm or teamwork, Codex
//! sub-agents). The coordinator is drawn as the pet herself and every member as one of her kittens.

use gpui_kit::{Hsla, SharedString};
use gpui_kit::component::Theme;
use rainy_protocol::{ExternalTeam, SessionSummary, TeamPost};

use crate::ui::optics::pet::{Look, Mood};

/// What a member does now, for its eyes, its label and the group it is listed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Working,
    Approval,
    Waiting,
    Idle,
    Done,
    Error,
    Retired,
}

impl State {
    pub fn mood(self) -> Mood {
        match self {
            Self::Working => Mood::Working,
            Self::Approval => Mood::Approval,
            Self::Waiting => Mood::Waiting,
            Self::Idle => Mood::Idle,
            Self::Done => Mood::Done,
            Self::Error => Mood::Error,
            Self::Retired => Mood::Retired,
        }
    }

    /// The message key of its label.
    pub fn label(self, external: bool) -> &'static str {
        match self {
            Self::Working if external => "agent.teamRunning",
            Self::Working => "agent.swarmRunning",
            Self::Approval => "agent.swarmApproval",
            Self::Waiting => "agent.teamWaiting",
            Self::Idle if external => "agent.teamIdle",
            Self::Idle => "agent.swarmIdle",
            Self::Done => "agent.teamDone",
            Self::Error if external => "agent.teamError",
            Self::Error => "agent.swarmError",
            Self::Retired if external => "agent.teamKilled",
            Self::Retired => "agent.swarmRetired",
        }
    }

    /// The colour of its label.
    pub fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Working => theme.link,
            Self::Approval => theme.warning,
            Self::Done => theme.success,
            Self::Error => theme.danger,
            Self::Waiting | Self::Idle => theme.muted_foreground,
            Self::Retired => theme.muted_foreground.opacity(0.6),
        }
    }

    /// The colour of the dot on its portrait.
    pub fn dot(self, theme: &Theme) -> Option<Hsla> {
        match self {
            Self::Working => Some(theme.success),
            Self::Approval => Some(theme.warning),
            Self::Error => Some(theme.danger),
            _ => None,
        }
    }

    /// The section of the member list it is in: working, waiting, done, stopped.
    pub fn section(self) -> usize {
        match self {
            Self::Working | Self::Approval => 0,
            Self::Waiting | Self::Idle => 1,
            Self::Done => 2,
            Self::Error | Self::Retired => 3,
        }
    }

    pub fn busy(self) -> bool {
        matches!(self, Self::Working | Self::Approval)
    }
}

/// One member, or the coordinator.
#[derive(Clone, Debug, PartialEq)]
pub struct Mate {
    /// The chat id (Rainy's swarm) or the external agent's id of it.
    pub key: String,
    /// Its handle without `@`, as posts name it; `lead` or `coordinator` for the coordinator.
    pub handle: String,
    /// The coordinator's name, `@handle`, or a teamwork role in its own words.
    pub name: String,
    pub lead: bool,
    pub look: Look,
    pub state: State,
    /// The message key of its kind (`agent.kindVerifier`…), for an external team.
    pub kind: Option<&'static str>,
    pub model: Option<String>,
    /// What it does now, or its chat's title.
    pub now: Option<String>,
    /// Its assignment from the plan.
    pub task: Option<String>,
    /// How deep in the tree it was started (external teams).
    pub depth: usize,
    /// It works in its own Git worktree.
    pub worktree: bool,
    /// Steps of its plan done and in all.
    pub steps: Option<(usize, usize)>,
}

/// One post of the board.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub key: u64,
    pub from: String,
    pub to: Vec<String>,
    pub text: SharedString,
    pub time: String,
    pub auto: bool,
}

impl Note {
    pub fn from_post(index: usize, post: &Post) -> Self {
        Self { key: (index + 1) as u64, from: post.from.clone(), to: post.to.clone(), text: post.text.clone(), time: clock(post.ts), auto: post.auto }
    }

    fn matches(&self, query: &str) -> bool {
        matches(&self.text, query) || matches(&self.from, query) || self.to.iter().any(|to| matches(to, query))
    }
}

/// Search the whole board once per query and only appended posts while the query stays put.
#[derive(Default)]
pub struct BoardFilter {
    pub rows: Vec<usize>,
    query: String,
    scanned: usize,
}

impl BoardFilter {
    /// The external CLI's bounded history can roll forward while the reader is scrolled up.
    /// Return the visible prefix length so the list can keep the same post and pixel offset.
    pub fn remove_prefix(&mut self, count: usize) -> usize {
        let removed = self.rows.partition_point(|&index| index < count);
        self.rows.drain(..removed);
        for index in &mut self.rows {
            *index -= count;
        }
        self.scanned = self.scanned.saturating_sub(count);
        removed
    }

    pub fn sync(&mut self, notes: &[Note], query: String) -> bool {
        let reset = self.query != query || self.scanned > notes.len();
        if reset {
            self.rows.clear();
            self.scanned = 0;
            self.query = query;
        }
        self.rows.extend((self.scanned..notes.len()).filter(|&index| notes[index].matches(&self.query)));
        self.scanned = notes.len();
        reset
    }
}

/// A part of the work and who does it, for the graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub title: String,
    /// Indexes into [`Crew::mates`].
    pub mates: Vec<usize>,
}

/// The swarm as the pane draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct Crew {
    pub title: String,
    pub goal: Option<String>,
    /// The coordinator first.
    pub mates: Vec<Mate>,
    /// Every post, oldest first. Only visible posts are laid out.
    pub notes: Vec<Note>,
    pub groups: Vec<Group>,
    /// An external agent's team, which the pane only shows.
    pub external: bool,
    /// The coordinator chat that `swarm.stop` stops (Rainy's swarm).
    pub stop: Option<String>,
}

impl Crew {
    /// Anyone still at work.
    pub fn live(&self) -> bool {
        self.mates.iter().any(|mate| mate.state.busy())
    }

    pub fn members(&self) -> impl Iterator<Item = &Mate> {
        self.mates.iter().filter(|mate| !mate.lead)
    }

    /// Members working, waiting and done.
    pub fn counts(&self) -> (usize, usize, usize) {
        let count = |section: usize| self.members().filter(|mate| mate.state.section() == section).count();
        (count(0), count(1), count(2))
    }

    /// The mate a post's sender or mention names: `lead`, `coordinator` or a handle, with or without `@`.
    pub fn mate_named(&self, name: &str) -> Option<&Mate> {
        let name = name.trim_start_matches('@');
        if matches!(name, "lead" | "coordinator") {
            return self.mates.iter().find(|mate| mate.lead);
        }
        self.mates.iter().find(|mate| mate.handle == name)
    }

    /// The look of a post's sender: hers for the coordinator, the member's kitten, else a kitten by its name.
    pub fn look_of(&self, name: &str) -> Look {
        self.mate_named(name).map(|mate| mate.look).unwrap_or_else(|| Look::Member(name.bytes().map(usize::from).sum()))
    }

    /// Of a group's members, how many are done and how many there are.
    pub fn done_of(&self, group: &Group) -> (usize, usize) {
        (group.mates.iter().filter(|&&index| self.mates[index].state == State::Done).count(), group.mates.len())
    }
}

/// Whether `text` holds `query` (already lowercase), ignoring case.
pub fn matches(text: &str, query: &str) -> bool {
    query.is_empty() || text.to_lowercase().contains(query)
}

/// `HH:MM` of a Unix millisecond time, local.
fn clock(ts: f64) -> String {
    if ts <= 0.0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp_millis(ts as i64).map(|time| time.with_timezone(&chrono::Local).format("%H:%M").to_string()).unwrap_or_default()
}

/// A post of Rainy's swarm board (`swarm.get`, `swarm.post`).
#[derive(Clone, Debug, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Post {
    pub id: String,
    pub ts: f64,
    pub from: String,
    pub to: Vec<String>,
    pub text: SharedString,
    #[serde(default)]
    pub auto: bool,
}

/// Keep live events that overtook a snapshot. A reordered prefix invalidates cached rows and
/// expansion keys, which are ordinal positions on Rainy's own board.
pub fn merge_snapshot(snapshot: &mut Vec<Post>, live: &[Post], before: usize) -> bool {
    for post in live.iter().skip(before) {
        if !snapshot.iter().any(|known| known.id == post.id) {
            snapshot.push(post.clone());
        }
    }
    !snapshot.starts_with(live)
}

/// Whether the member `handle` posted after the last post that asked something of it: its report is in.
fn reported(posts: &[Post], handle: &str) -> bool {
    let named = |name: &str| matches!(name.trim_start_matches('@'), "all") || name.trim_start_matches('@') == handle;
    let last_from = posts.iter().rposition(|post| post.from.trim_start_matches('@') == handle);
    let last_to = posts.iter().rposition(|post| post.to.iter().any(|to| named(to)));
    last_from.is_some_and(|from| last_to.is_none_or(|to| from > to))
}

/// Rainy's swarm of `coordinator`: its chats in `summaries`, its board `posts`; `coordinator_name` and `untitled`
/// name the coordinator and a chat without a title.
pub fn of_swarm(coordinator: &str, summaries: &[SessionSummary], posts: &[Post], coordinator_name: &str, untitled: &str, mut notes: Vec<Note>) -> Crew {
    let mut chats: Vec<&SessionSummary> = summaries.iter().filter(|summary| summary.swarm.as_ref().is_some_and(|link| link.coordinator == coordinator)).collect();
    chats.sort_by(|left, right| (left.id != coordinator).cmp(&(right.id != coordinator)).then(left.created_at.total_cmp(&right.created_at)));
    let state_of = |chat: &SessionSummary| {
        if chat.archived {
            State::Retired
        } else if chat.awaiting_approval == Some(true) {
            State::Approval
        } else if chat.status == "running" || chat.status == "compacting" {
            State::Working
        } else if chat.status == "error" {
            State::Error
        } else {
            State::Idle
        }
    };
    let mut mates = Vec::new();
    let mut title = String::new();
    for chat in &chats {
        let lead = chat.id == coordinator;
        let handle = chat.swarm.as_ref().map(|link| link.name.clone()).unwrap_or_default();
        let chat_title = (!chat.title.trim().is_empty()).then(|| chat.title.clone());
        if lead {
            title = chat_title.clone().unwrap_or_else(|| untitled.to_owned());
        }
        let index = mates.len();
        mates.push(Mate {
            key: chat.id.clone(),
            handle: if lead { "coordinator".into() } else { handle.clone() },
            name: if lead { coordinator_name.to_owned() } else { format!("@{handle}") },
            lead,
            look: if lead { Look::Lead } else { Look::Member(index.saturating_sub(1)) },
            state: match state_of(chat) {
                State::Idle if !lead && reported(posts, &handle) => State::Done,
                state => state,
            },
            kind: None,
            model: None,
            // A worker's chat is often titled by its handle, which its name already says.
            now: chat_title.filter(|title| lead || title.trim_start_matches('@') != handle),
            task: None,
            depth: usize::from(!lead),
            worktree: chat.worktree.is_some(),
            steps: None,
        });
    }
    let groups = mates
        .iter()
        .enumerate()
        .filter(|(_, mate)| !mate.lead)
        .map(|(index, mate)| Group { title: mate.now.clone().unwrap_or_else(|| mate.name.clone()), mates: vec![index] })
        .collect();
    notes.extend(posts.iter().enumerate().skip(notes.len()).map(|(index, post)| Note::from_post(index, post)));
    Crew { title, goal: None, mates, notes, groups, external: false, stop: Some(coordinator.to_owned()) }
}

/// The message key of an external member's kind.
fn kind_label(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "worker" => "agent.kindWorker",
        "verifier" => "agent.kindVerifier",
        "monitor" => "agent.kindMonitor",
        "teamwork" => "agent.kindTeamwork",
        "orchestrator" => "agent.kindOrchestrator",
        "explorer" => "agent.kindExplorer",
        "challenger" => "agent.kindChallenger",
        "interviewer" => "agent.kindInterviewer",
        "auditor" => "agent.kindAuditor",
        "browser" => "agent.kindBrowser",
        "subagent" => "agent.kindSubagent",
        _ => return None,
    })
}

/// `HH:MM` of an external post: the local time the agent wrote, else its timestamp.
fn post_time(post: &TeamPost) -> String {
    post.time.as_deref().and_then(|time| time.get(11..16)).map(str::to_owned).unwrap_or_else(|| clock(post.ts))
}

/// The team of an external agent's chat; `running` whether the chat itself works now, `lead_name` and `fallback_title`
/// name the chat's own agent and a team without a title, `others` the graph's group of members in no thread.
pub fn of_team(team: &ExternalTeam, running: bool, lead_name: &str, fallback_title: &str, others: &str, mut notes: Vec<Note>) -> Crew {
    let mut member_index = 0;
    let mates: Vec<Mate> = team
        .members
        .iter()
        .map(|member| {
            let lead = member.kind == "lead";
            let state = match member.status.as_str() {
                // The chat's own agent works while the chat runs, whatever the team last said.
                _ if lead && running => State::Working,
                "running" if lead => State::Idle,
                "running" => State::Working,
                "waiting" => State::Waiting,
                "done" => State::Done,
                "error" => State::Error,
                "killed" => State::Retired,
                _ => State::Idle,
            };
            let look = if lead {
                Look::Lead
            } else {
                member_index += 1;
                Look::Member(member_index - 1)
            };
            let name = if lead {
                lead_name.to_owned()
            } else if matches!(member.kind.as_str(), "worker" | "verifier" | "monitor" | "subagent") {
                format!("@{}", member.name)
            } else {
                member.name.clone()
            };
            let done = member.steps.iter().filter(|step| step.status == "completed").count();
            Mate {
                key: member.id.clone(),
                handle: if lead { "lead".into() } else { member.name.clone() },
                name,
                lead,
                look,
                state,
                kind: kind_label(&member.kind),
                model: member.model.clone(),
                now: member.focus.clone().or_else(|| member.activity.clone()),
                task: member.task.clone(),
                depth: member.depth as usize,
                worktree: false,
                steps: (!member.steps.is_empty()).then_some((done, member.steps.len())),
            }
        })
        .collect();
    let index_of = |name: &str| mates.iter().position(|mate| !mate.lead && mate.handle == name);
    let mut groups: Vec<Group> = team
        .threads
        .iter()
        .map(|thread| Group { title: thread.title.clone(), mates: thread.members.iter().filter_map(|name| index_of(name)).collect() })
        .filter(|group| !group.mates.is_empty())
        .collect();
    let placed: Vec<usize> = groups.iter().flat_map(|group| group.mates.iter().copied()).collect();
    let loose: Vec<usize> = (0..mates.len()).filter(|index| !mates[*index].lead && !placed.contains(index)).collect();
    if groups.is_empty() {
        // No plan: every member is a part of its own.
        groups = loose.into_iter().map(|index| Group { title: mates[index].task.clone().unwrap_or_else(|| mates[index].name.clone()), mates: vec![index] }).collect();
    } else if !loose.is_empty() {
        groups.push(Group { title: others.to_owned(), mates: loose });
    }
    notes.extend(team.posts.iter().skip(notes.len()).map(|post| Note {
        key: post.seq, from: post.from.clone(), to: post.to.clone(), text: post.text.clone().into(), time: post_time(post), auto: false,
    }));
    Crew {
        title: team.title.clone().unwrap_or_else(|| fallback_title.to_owned()),
        goal: team.goal.clone(),
        mates,
        notes,
        groups,
        external: true,
        stop: None,
    }
}

#[cfg(test)]
mod tests {
    use rainy_protocol::{SwarmLink, TeamMember, TeamThread};
    use serde_json::json;

    use super::*;

    fn chat(id: &str, lead: &str, name: &str, status: &str, created: f64) -> SessionSummary {
        let mut summary: SessionSummary = serde_json::from_value(json!({
            "id": id, "cwd": "", "title": format!("{name} work"), "createdAt": created, "updatedAt": created, "archived": false, "pinned": false, "status": status
        }))
        .unwrap();
        summary.swarm = Some(SwarmLink { coordinator: lead.into(), name: name.into() });
        summary
    }

    #[test]
    fn a_rainy_swarm_has_her_first_and_a_kitten_for_each_worker() {
        let summaries = vec![chat("w2", "c", "beta", "idle", 3.0), chat("c", "c", "coordinator", "running", 1.0), chat("w1", "c", "alpha", "running", 2.0)];
        let posts: Vec<Post> = (0..3).map(|i| Post { id: i.to_string(), ts: 0.0, from: "coordinator".into(), to: vec!["alpha".into()], text: "go".into(), auto: false }).collect();
        let crew = of_swarm("c", &summaries, &posts, "Coordinator", "New chat", Vec::new());
        assert_eq!(crew.mates.iter().map(|mate| mate.handle.as_str()).collect::<Vec<_>>(), ["coordinator", "alpha", "beta"]);
        assert_eq!(crew.mates.iter().map(|mate| mate.look).collect::<Vec<_>>(), [Look::Lead, Look::Member(0), Look::Member(1)]);
        assert_eq!((crew.mates[1].state, crew.mates[2].state), (State::Working, State::Idle));
        assert!(crew.live() && crew.stop.as_deref() == Some("c") && !crew.external);
        assert_eq!(crew.groups.iter().map(|group| group.mates.clone()).collect::<Vec<_>>(), [vec![1], vec![2]]);
        assert_eq!(crew.notes.len(), 3);
        assert_eq!(crew.look_of("@alpha"), Look::Member(0));
        assert_eq!(crew.look_of("coordinator"), Look::Lead);
        assert_eq!(crew.counts(), (1, 1, 0));
        // A worker that reported after its last brief is done, until it is asked again.
        let mut posts = posts;
        posts.push(Post { id: "r".into(), ts: 0.0, from: "beta".into(), to: vec!["coordinator".into()], text: "done".into(), auto: true });
        let crew = of_swarm("c", &summaries, &posts, "Coordinator", "New chat", crew.notes);
        assert_eq!(crew.mates[2].state, State::Done);
        posts.push(Post { id: "again".into(), ts: 0.0, from: "coordinator".into(), to: vec!["@all".into()], text: "more".into(), auto: false });
        assert_eq!(of_swarm("c", &summaries, &posts, "Coordinator", "New chat", crew.notes).mates[2].state, State::Idle);
    }

    #[test]
    fn late_snapshot_keeps_live_posts_once_and_detects_shifted_row_keys() {
        let post = |id: &str| Post {
            id: id.into(), ts: 0.0, from: "parser".into(), to: vec!["coordinator".into()], text: "done".into(), auto: true,
        };
        let mut snapshot = vec![post("a"), post("b")];
        let live = vec![post("b"), post("c")];
        assert!(merge_snapshot(&mut snapshot, &live, 0));
        assert_eq!(snapshot, [post("a"), post("b"), post("c")]);
        let live = snapshot.clone();
        snapshot.pop();
        assert!(!merge_snapshot(&mut snapshot, &live, 2));
        assert_eq!(snapshot, live);
    }

    #[test]
    fn board_search_finds_old_posts_and_only_adds_matching_updates() {
        let mut filter = BoardFilter::default();
        let mut notes: Vec<_> = (0..500).map(|i| Note {
            key: i, from: "a".into(), to: vec!["lead".into()], text: format!("Item-{i}").into(), time: String::new(), auto: false,
        }).collect();
        assert!(filter.sync(&notes, "item-0".into()));
        assert_eq!(filter.rows, [0]);
        notes.push(Note { key: 500, from: "Item-0".into(), ..notes[1].clone() });
        assert!(!filter.sync(&notes, "item-0".into()));
        assert_eq!(filter.rows, [0, 500]);
        assert!(filter.sync(&notes, "lead".into()));
        assert_eq!(filter.rows.len(), 501);
        assert!(filter.sync(&notes[..3], "lead".into()));
        assert_eq!(filter.rows, [0, 1, 2]);
    }

    #[test]
    fn an_external_team_groups_its_members_by_the_plan() {
        let member = |id: &str, name: &str, kind: &str, status: &str| TeamMember {
            id: id.into(),
            name: name.into(),
            kind: kind.into(),
            status: status.into(),
            ..TeamMember::default()
        };
        let team = ExternalTeam {
            session_id: "s".into(),
            source: "antigravity".into(),
            title: Some("Find it".into()),
            goal: None,
            members: vec![member("0", "lead", "lead", "running"), member("1", "parser", "worker", "running"), member("2", "check", "verifier", "done"), member("3", "watch", "monitor", "waiting")],
            posts: vec![TeamPost { seq: 4, from: "lead".into(), to: vec!["parser".into()], text: "hi".into(), ts: 0.0, time: Some("2026-12-10 06:09:00".into()) }],
            last_post: 4,
            threads: vec![TeamThread { id: "t".into(), title: "Parse".into(), goal: None, members: vec!["parser".into(), "check".into()] }],
            revision: 1,
        };
        let crew = of_team(&team, false, "Lead", "Team", "Others", Vec::new());
        assert_eq!(crew.mates[0].state, State::Idle, "the lead runs only while the chat does");
        assert_eq!(crew.groups.len(), 2);
        assert_eq!((crew.groups[1].title.as_str(), crew.groups[1].mates.clone()), ("Others", vec![3]));
        assert_eq!(crew.done_of(&crew.groups[0]), (1, 2));
        assert_eq!(crew.notes[0].time, "06:09");
        assert_eq!(crew.mates[2].kind, Some("agent.kindVerifier"));
        assert!(of_team(&team, true, "Lead", "Team", "Others", crew.notes).mates[0].state == State::Working);
    }
}
