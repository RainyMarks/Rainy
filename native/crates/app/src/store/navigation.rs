//! A project landing page, a fresh task and a saved conversation have different selection identities.
use super::{Store, StoreEvent};
use gpui_kit::Context;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DraftKey {
    pub target: String,
    pub session: Option<String>,
    pub route: DraftRoute,
    pub team: bool,
}

#[derive(Clone)]
pub struct DraftEntry {
    pub key: DraftKey,
    pub preview: String,
}

impl Store {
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
        let route = DraftRoute { workspace, serial: self.selections + 1 };
        self.start_draft(route, carry, cx);
    }

    pub fn set_saved_drafts(&mut self, saved: Vec<DraftEntry>, cx: &mut Context<Self>) {
        self.saved_drafts = saved;
        cx.emit(StoreEvent::SummariesChanged);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
