//! One destination per tab. Sidebar groups remember their last tab for the lifetime of the dialog.

use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Section, SettingsView};
use crate::ui::{tr, trf};

pub(super) struct Group {
    title: &'static str,
    pages: &'static [Section],
}

use Section::*;

const GROUPS: [Group; 5] = [
    Group { title: "settings.navWorkbench", pages: &[General, Appearance, Markdown] },
    Group { title: "settings.navModels", pages: &[Models, External, EditorAi, Proxy] },
    Group { title: "settings.navAgent", pages: &[Prompts, Memory, Skills, Extensions] },
    Group { title: "settings.navEnvironment", pages: &[Tools, Runtime, Ssh] },
    Group { title: "settings.navSystem", pages: &[Security, Integration] },
];

impl Section {
    fn group(self) -> Option<usize> {
        GROUPS.iter().position(|group| group.pages.contains(&self))
    }

    fn label(self) -> &'static str {
        match self {
            General => "settings.navGeneral",
            Appearance => "settings.navAppearance",
            Markdown => "settings.groupMarkdown",
            Models => "settings.modelsTabProfiles",
            External => "settings.modelsTabAgents",
            EditorAi => "settings.modelsTabFeatures",
            Proxy => "settings.proxyTitle",
            Prompts => "settings.navPrompts",
            Memory => "settings.navMemory",
            Skills => "settings.skillsTitle",
            Extensions => "settings.mcpTitle",
            Tools => "settings.navTools",
            Runtime => "settings.navRuntime",
            Ssh => "settings.sshTitle",
            Security => "settings.navSecurity",
            Integration => "native.groupSystem",
            About => "settings.navAbout",
        }
    }

    fn icon(self) -> Icon {
        match self {
            General | Appearance | Markdown => Icon::new(IconName::Settings),
            Models | External | EditorAi | Proxy => Icon::new(IconName::Cpu),
            Prompts | Memory | Skills | Extensions => Icon::new(gpui_kit::assets::IconName::Sparkles),
            Tools | Runtime | Ssh => Icon::new(gpui_kit::assets::IconName::Wrench),
            Security | Integration => Icon::new(gpui_kit::assets::IconName::ShieldCheck),
            About => Icon::new(IconName::Info),
        }
    }

    // Search labels, never live form values or private server details.
    fn terms(self) -> &'static [&'static str] {
        match self {
            General => &["settings.languageTitle", "settings.groupChat", "settings.busyEnterTitle", "settings.stepDetailTitle", "settings.usageTitle", "settings.contextStrategyTitle", "settings.notifyTitle", "settings.liveDetailsTitle"],
            Appearance => &["settings.groupFonts", "settings.groupColors", "settings.colorModeTitle", "settings.opticsTitle", "settings.fontSizeTitle", "settings.accentTitle", "settings.colorSchemeTitle", "settings.groupEffects"],
            Markdown => &["settings.imageFolderTitle", "settings.typewriterTitle", "settings.focusModeTitle"],
            Models => &["settings.settingsDefaultModel", "settings.settingsBaseUrl", "settings.settingsProvider", "settings.settingsApiModel", "settings.settingsLocalModel"],
            External => &["settings.agentServerLead"],
            EditorAi => &["settings.editorAiTitle", "settings.webSearchNoKey"],
            Proxy => &["settings.proxyTitle"],
            Prompts => &["settings.settingsGlobalPrompt"],
            Memory => &["settings.settingsMemory"],
            Skills | Extensions => &[],
            Tools => &["settings.localToolsTitle", "settings.linuxToolsTitle", "settings.modulesTitle"],
            Runtime => &["settings.settingsExecutionTarget", "settings.runtimeLead"],
            Ssh => &["settings.sshHost"],
            Security => &["settings.navSecurity"],
            Integration => &["native.contextMenuTitle", "native.defaultAppsTitle", "native.fileTypesTitle"],
            About => &["settings.diagnosticsTitle", "native.checkUpdates", "native.autoUpdateTitle", "settings.licenseTitle"],
        }
    }
}

pub(super) struct Navigation {
    last: [Section; GROUPS.len()],
}

impl Navigation {
    pub fn new(section: Section) -> Self {
        let mut nav = Self { last: GROUPS.each_ref().map(|g| g.pages[0]) };
        nav.visit(section);
        nav
    }

    pub fn visit(&mut self, section: Section) {
        if let Some(index) = section.group() {
            self.last[index] = section;
        }
    }
}

fn results(query: &str, cx: &App) -> Vec<Section> {
    let query = query.trim().to_lowercase();
    let mut matches = Vec::new();
    for page in GROUPS.iter().flat_map(|group| group.pages.iter().copied()).chain([About]) {
        let label = tr(cx, page.label()).to_lowercase();
        let primary = label.contains(&query);
        let group = page.group().is_some_and(|i| tr(cx, GROUPS[i].title).to_lowercase().contains(&query));
        if primary || group || page.terms().iter().any(|key| tr(cx, key).to_lowercase().contains(&query)) {
            matches.push((!primary, page));
        }
    }
    matches.sort_by_key(|(secondary, _)| *secondary);
    matches.into_iter().map(|(_, page)| page).collect()
}

impl SettingsView {
    pub(super) fn select_search_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        if !query.trim().is_empty() && let Some(page) = results(&query, cx).first() {
            self.set_section(*page, window, cx);
        }
    }

    pub(super) fn render_nav(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let item = |page: Section, label: &'static str, active: bool, cx: &mut Context<Self>| {
            h_flex()
                .id(SharedString::from(format!("settings-nav-{label}")))
                .flex_none()
                .min_h(px(34.))
                .px_2p5()
                .py_1()
                .gap_2()
                .rounded(theme.radius)
                .text_sm()
                .cursor_pointer()
                .when(active, |this| this.bg(theme.list_active).font_semibold())
                .when(!active, |this| this.hover(|style| style.bg(theme.list_hover)))
                .on_click(cx.listener(move |this, _, window, cx| this.set_section(page, window, cx)))
                .child(page.icon().small().text_color(if active { theme.primary } else { theme.muted_foreground }))
                .child(div().flex_1().min_w_0().child(tr(cx, label)))
        };
        let query = self.search.read(cx).value();
        let mut list = v_flex().gap_1();
        if query.trim().is_empty() {
            for (i, group) in GROUPS.iter().enumerate() {
                let page = self.navigation.last[i];
                let hints = group.pages.iter().map(|s| tr(cx, s.label()).to_string()).collect::<Vec<_>>().join(" · ");
                list = list.child(item(page, group.title, self.section.group() == Some(i), cx)
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(hints.clone()).build(window, cx)));
            }
        } else {
            let found = results(&query, cx);
            if found.is_empty() {
                list = list.child(div().px_2().py_3().text_xs().text_color(theme.muted_foreground).child(tr(cx, "settings.noResults")));
            }
            for page in found {
                list = list.child(item(page, page.label(), self.section == page, cx));
            }
        }
        v_flex()
            .w(px(if compact { 154. } else { 188. }))
            .flex_none()
            .h_full()
            .p_2p5()
            .gap_2()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .child(div().flex_none().px_2().py_1().text_lg().font_semibold().child(tr(cx, "settings.title")))
            .child(Input::new(&self.search).small().cleanable(true).prefix(Icon::new(IconName::Search).small().text_color(theme.muted_foreground)))
            .child(div().id(if query.trim().is_empty() { "settings-nav-scroll" } else { "settings-results" }).flex_1().min_h_0().overflow_y_scroll().child(list))
            .child(
                v_flex().flex_none().gap_1().pt_2().border_t_1().border_color(theme.border)
                    .child(
                        h_flex()
                            .id("settings-about")
                            .rounded(theme.radius)
                            .px_2()
                            .py_1()
                            .gap_2()
                            .cursor_pointer()
                            .when(self.section == About, |this| this.bg(theme.list_active))
                            .when(self.section != About, |this| this.hover(|style| style.bg(theme.list_hover)))
                            .on_click(cx.listener(|this, _, window, cx| this.set_section(About, window, cx)))
                            .child(img("brand/rainy-mark.svg").size(px(24.)))
                            .child(v_flex().flex_1().min_w_0()
                                .child(div().text_sm().child(tr(cx, About.label())))
                                .child(div().text_xs().text_color(theme.muted_foreground).child(trf(cx, "settings.appVersion", &[("version", &env!("CARGO_PKG_VERSION"))])))),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut tabs = h_flex().flex_1().min_w_0().flex_wrap().gap_1();
        if let Some(index) = self.section.group() {
            for &page in GROUPS[index].pages {
                let active = self.section == page;
                tabs = tabs.child(
                    div()
                        .id(SharedString::from(format!("tab-{}", page.label())))
                        .flex_none()
                        .text_sm()
                        .rounded(theme.radius)
                        .px_2p5()
                        .py_1p5()
                        .cursor_pointer()
                        .when(active, |this| this.bg(theme.list_active).font_semibold())
                        .when(!active, |this| this.text_color(theme.muted_foreground).hover(|style| style.bg(theme.list_hover).text_color(theme.foreground)))
                        .on_click(cx.listener(move |this, _, window, cx| this.set_section(page, window, cx)))
                        .child(tr(cx, page.label())),
                );
            }
        } else {
            tabs = tabs.child(div().px_2().font_semibold().child(tr(cx, self.section.label())));
        }
        tabs.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use ::core::prelude::v1::test;
    use super::*;

    #[test]
    fn a_group_returns_to_the_last_tab_without_changing_other_groups() {
        let mut navigation = Navigation::new(Proxy);
        navigation.visit(Prompts);
        navigation.visit(Extensions);
        navigation.visit(About);
        assert_eq!(navigation.last, [General, Proxy, Extensions, Tools, Security]);
        for (index, group) in GROUPS.iter().enumerate() {
            for page in group.pages {
                assert_eq!(page.group(), Some(index));
            }
        }
    }
}
