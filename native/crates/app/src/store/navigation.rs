//! A project landing page, a fresh task and a saved conversation have different selection identities.
use super::{Store, StoreEvent};
use gpui_kit::Context;
use rainy_protocol::ModelSelection;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DraftRoute {
    pub workspace: Option<String>,
    /// Zero is the reusable project page. Fresh drafts have distinct, nonzero IDs.
    pub serial: u64,
}

impl DraftRoute {
    pub fn project(id: String) -> Self {
        Self { workspace: Some(id), serial: 0 }
    }
    pub fn home(&self) -> bool {
        self.workspace.is_some() && self.serial == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DraftKey {
    pub target: String,
    pub session: Option<String>,
    pub route: DraftRoute,
    pub team: bool,
}

/// Remember the model a chat just left. Its current model still comes from the Host.
#[derive(Default)]
pub(crate) struct EffortHistory(std::collections::VecDeque<(DraftKey, ModelSelection)>);

impl EffortHistory {
    pub(crate) fn remember(&mut self, key: DraftKey, selection: ModelSelection) {
        self.0.retain(|(route, item)| *route != key || item.provider != selection.provider || item.model != selection.model);
        self.0.push_front((key, selection));
        self.0.truncate(128);
    }

    pub(crate) fn get(&self, key: &DraftKey, provider: &str, model: &str) -> Option<&str> {
        self.0.iter().find(|(route, item)| route == key && item.provider == provider && item.model == model)
            .and_then(|(_, item)| item.thinking.as_deref())
    }
}

#[derive(Clone)]
pub struct DraftEntry {
    pub key: DraftKey,
    pub preview: String,
}

/// In-memory navigation for one execution target. An unsent task is identified by the same
/// route as its draft. Its text, attachments and permissions never enter the navigation stack.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Visit {
    Session(String),
    Draft(DraftRoute),
}

#[derive(Default)]
pub struct NavigationHistory {
    target: String,
    entries: Vec<Visit>,
    position: usize,
}

const MAX_VISITS: usize = 96;

impl NavigationHistory {
    fn record(&mut self, target: &str, visit: Visit) {
        if self.target != target {
            self.target = target.to_owned();
            self.entries.clear();
            self.position = 0;
        }
        if self.entries.get(self.position) == Some(&visit) { return; }
        self.entries.truncate(self.position + 1);
        self.entries.push(visit);
        if self.entries.len() > MAX_VISITS { self.entries.remove(0); }
        self.position = self.entries.len() - 1;
    }

    // The composer publishes the outgoing draft just after selection changes. Until then
    // an empty composer can be the current position, but can never be a destination.
    fn prune_drafts(&mut self, saved: &[DraftEntry]) {
        let current = self.position;
        let mut index = 0;
        let mut removed = 0;
        self.entries.retain(|visit| {
            let keep = index == current || match visit {
                Visit::Session(_) => true,
                Visit::Draft(route) => route.home() || saved_draft(saved, &self.target, route).is_some(),
            };
            if !keep && index < current { removed += 1; }
            index += 1;
            keep
        });
        self.position -= removed;
    }

    pub(crate) fn destination(&self, target: &str, forward: bool, available: impl Fn(&Visit) -> bool) -> Option<(usize, &Visit)> {
        if self.target != target { return None; }
        let current = self.entries.get(self.position)?;
        let mut index = self.position;
        loop {
            index = if forward { index + 1 } else { index.checked_sub(1)? };
            let candidate = self.entries.get(index)?;
            if candidate != current && available(candidate) { return Some((index, candidate)); }
        }
    }

    pub(crate) fn seek(&mut self, index: usize) {
        // Move before Store::select. Its normal recording path then sees a duplicate
        // and keeps the forward branch intact until the next explicit selection.
        self.position = index;
    }
}

pub(crate) fn saved_draft<'a>(saved: &'a [DraftEntry], target: &str, route: &DraftRoute) -> Option<&'a DraftKey> {
    saved.iter().map(|d| &d.key).find(|key| key.target == target && key.session.is_none() && &key.route == route)
}

impl Store {
    pub(crate) fn record_navigation(&mut self) {
        let Some(target) = self.target.as_ref() else { return };
        let visit = match &self.selected {
            Some(id) => Visit::Session(id.clone()),
            None => Visit::Draft(self.draft.clone()),
        };
        self.navigation.record(target.id(), visit);
    }

    pub fn target_id(&self) -> String {
        self.target.as_ref().map(|t| t.id().to_owned()).unwrap_or_default()
    }

    pub fn draft_key(&self, team: bool) -> DraftKey {
        DraftKey {
            target: self.target_id(), session: self.selected.clone(), team,
            route: if self.selected.is_none() { self.draft.clone() } else { DraftRoute::default() },
        }
    }

    pub fn start_draft(&mut self, route: DraftRoute, carry: bool, cx: &mut Context<Self>) {
        self.carry_draft = carry && self.selected.is_none();
        // Explicit rebinding must never silently send a private draft to a project's entire team.
        self.draft_team = (carry || route.workspace.is_none()).then_some(false);
        self.draft = route;
        if self.selected.is_none() { self.selections += 1; }
        self.select(None, cx);
    }

    pub fn fresh_draft(&mut self, workspace: Option<String>, carry: bool, cx: &mut Context<Self>) {
        let highest = self.saved_drafts.iter().map(|d| d.key.route.serial).max().unwrap_or(0);
        let route = DraftRoute { workspace, serial: self.selections.max(self.draft.serial).max(highest).saturating_add(1) };
        self.start_draft(route, carry, cx);
    }

    pub fn set_saved_drafts(&mut self, saved: Vec<DraftEntry>, cx: &mut Context<Self>) {
        self.navigation.prune_drafts(&saved);
        self.saved_drafts = saved;
        cx.emit(StoreEvent::SummariesChanged);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigating_an_existing_entry_does_not_overwrite_the_forward_branch() {
        let mut trail = NavigationHistory::default();
        let project = Visit::Draft(DraftRoute::project("a".into()));
        let chat = Visit::Session("b".into());
        trail.record("local", project.clone());
        trail.record("local", project.clone());
        assert!(trail.destination("local", false, |_| true).is_none());
        trail.record("local", chat.clone());
        let (index, previous) = trail.destination("local", false, |_| true).unwrap();
        assert_eq!(previous, &project);
        trail.seek(index);
        trail.record("local", project);
        assert_eq!(trail.destination("local", true, |_| true).unwrap().1, &chat);
        trail.record("local", Visit::Session("c".into()));
        assert!(trail.destination("local", true, |_| true).is_none());
    }

    #[test]
    fn navigation_skips_empty_drafts_missing_destinations_and_other_hosts() {
        let mut trail = NavigationHistory::default();
        let draft = DraftRoute { workspace: Some("p".into()), serial: 7 };
        let saved = DraftEntry {
            key: DraftKey { target: "local".into(), session: None, route: draft.clone(), team: true },
            preview: "test".into(),
        };
        let home = Visit::Draft(DraftRoute::project("p".into()));
        trail.record("local", home.clone());
        trail.record("local", Visit::Draft(Default::default()));
        trail.record("local", Visit::Draft(draft.clone()));
        trail.record("local", Visit::Session("archived".into()));
        trail.record("local", Visit::Session("selected".into()));
        let available = |visit: &Visit| !matches!(visit, Visit::Session(id) if id == "archived");
        trail.prune_drafts(&[saved]);
        assert_eq!(trail.destination("local", false, available).unwrap().1, &Visit::Draft(draft));
        trail.prune_drafts(&[]);
        assert_eq!(trail.destination("local", false, available).unwrap().1, &home);
        assert!(trail.destination("ssh", false, available).is_none());
        trail.record("ssh", Visit::Session("remote".into()));
        assert!(trail.destination("ssh", false, available).is_none());
    }

    #[test]
    fn one_project_page_but_independent_tasks_targets_and_modes() {
        let page = DraftKey { target: "windows".into(), session: None, route: DraftRoute::project("p".into()), team: false };
        let mut keys = std::collections::HashSet::new();
        for target in ["windows", "wsl", "ssh"] {
            for project in [None, Some("p"), Some("other")] {
                for serial in 0..3 {
                    for team in [true, false] {
                        let route = DraftRoute { workspace: project.map(str::to_owned), serial };
                        assert_eq!(route.home(), project.is_some() && serial == 0);
                        assert!(keys.insert(DraftKey { target: target.to_owned(), session: None, route, team }));
                    }
                }
            }
        }
        assert!(keys.contains(&page));
    }
}
