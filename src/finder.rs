// finder.rs — compact, filtered element lookup for agents.
//
// `cua find` exists because a full observation is the wrong shape for a
// question like "where is the Save button": the tree carries every container,
// every rectangle and every state field, and an agent pays for all of it on
// every model turn. A find answer is one line per element, filtered before it
// is printed, and still publishes the immutable observation its indices belong
// to, so `click --index` keeps the same guard and relocation path as `state`.
use crate::uia::{Node, Tree};

pub const DEFAULT_LIMIT: usize = 40;
pub const MAX_LIMIT: usize = 500;
/// Names longer than this are truncated in a line: a list row can carry a whole
/// paragraph, and the agent does not need it to pick the row.
pub const NAME_CLIP: usize = 80;
pub const VALUE_CLIP: usize = 60;

/// Control types an agent can usually act on. Kept next to the finder because
/// `--interactive` is a delivery filter, not a UIA concept.
const INTERACTIVE: &[&str] = &[
    "Button",
    "CheckBox",
    "ComboBox",
    "DataItem",
    "Edit",
    "HeaderItem",
    "Hyperlink",
    "ListItem",
    "MenuItem",
    "RadioButton",
    "ScrollBar",
    "Slider",
    "Spinner",
    "SplitButton",
    "TabItem",
    "Thumb",
    "TreeItem",
];

const CONTROL_TYPES: &[&str] = &[
    "AppBar",
    "Button",
    "Calendar",
    "CheckBox",
    "ComboBox",
    "Custom",
    "DataGrid",
    "DataItem",
    "Document",
    "Edit",
    "Group",
    "Header",
    "HeaderItem",
    "Hyperlink",
    "Image",
    "List",
    "ListItem",
    "Menu",
    "MenuBar",
    "MenuItem",
    "Pane",
    "ProgressBar",
    "RadioButton",
    "ScrollBar",
    "SemanticZoom",
    "Separator",
    "Slider",
    "Spinner",
    "SplitButton",
    "StatusBar",
    "Tab",
    "TabItem",
    "Table",
    "Text",
    "Thumb",
    "TitleBar",
    "ToolBar",
    "ToolTip",
    "Tree",
    "TreeItem",
    "Window",
];

/// Aliases agents actually type. Keys are lowercased with spaces, dashes and
/// underscores removed, so "menu item", "menu-item" and "menuitem" agree.
const ROLE_ALIASES: &[(&str, &str)] = &[
    ("btn", "Button"),
    ("button", "Button"),
    ("checkbox", "CheckBox"),
    ("check", "CheckBox"),
    ("combo", "ComboBox"),
    ("combobox", "ComboBox"),
    ("dropdown", "ComboBox"),
    ("select", "ComboBox"),
    ("edit", "Edit"),
    ("input", "Edit"),
    ("textbox", "Edit"),
    ("field", "Edit"),
    ("text", "Text"),
    ("label", "Text"),
    ("link", "Hyperlink"),
    ("hyperlink", "Hyperlink"),
    ("list", "List"),
    ("listitem", "ListItem"),
    ("item", "ListItem"),
    ("menu", "Menu"),
    ("menuitem", "MenuItem"),
    ("menubar", "MenuBar"),
    ("radio", "RadioButton"),
    ("radiobutton", "RadioButton"),
    ("tab", "Tab"),
    ("tabitem", "TabItem"),
    ("tree", "Tree"),
    ("treeitem", "TreeItem"),
    ("table", "Table"),
    ("datagrid", "DataGrid"),
    ("dataitem", "DataItem"),
    ("cell", "DataItem"),
    ("row", "DataItem"),
    ("slider", "Slider"),
    ("spinner", "Spinner"),
    ("image", "Image"),
    ("img", "Image"),
    ("icon", "Image"),
    ("document", "Document"),
    ("doc", "Document"),
    ("pane", "Pane"),
    ("panel", "Pane"),
    ("group", "Group"),
    ("window", "Window"),
    ("dialog", "Window"),
    ("toolbar", "ToolBar"),
    ("statusbar", "StatusBar"),
    ("progress", "ProgressBar"),
    ("progressbar", "ProgressBar"),
    ("header", "HeaderItem"),
];

#[derive(Clone, Debug, Default)]
pub struct Query {
    /// case-insensitive substring of the accessible name
    pub name: Option<String>,
    /// control type name or an alias ("button", "edit", "menu item", ...)
    pub role: Option<String>,
    /// case-insensitive substring of the automation id
    pub aid: Option<String>,
    /// case-insensitive substring of the window class
    pub class: Option<String>,
    /// case-insensitive substring of the name or the value
    pub text: Option<String>,
    pub interactive: bool,
    pub offscreen: bool,
    /// skip the unnamed Pane/Group/Custom noise (ignored when a filter is set)
    pub all: bool,
    pub limit: Option<usize>,
}

impl Query {
    /// True when the caller narrowed the answer, which disables the noise
    /// filter: asking for panes must return panes.
    pub fn explicit(&self) -> bool {
        self.name.is_some()
            || self.role.is_some()
            || self.aid.is_some()
            || self.class.is_some()
            || self.text.is_some()
            || self.interactive
    }
}

pub fn normalize_role(raw: &str) -> String {
    let key: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .collect();
    if let Some((_, canon)) = ROLE_ALIASES.iter().find(|(alias, _)| *alias == key) {
        return (*canon).to_string();
    }
    CONTROL_TYPES
        .iter()
        .find(|t| t.eq_ignore_ascii_case(raw.trim()))
        .map(|t| (*t).to_string())
        .unwrap_or_else(|| raw.trim().to_string())
}

pub fn is_interactive(ctype: &str) -> bool {
    INTERACTIVE.iter().any(|t| t.eq_ignore_ascii_case(ctype))
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn noise(n: &Node) -> bool {
    let unnamed = n.name.trim().is_empty() && n.value.as_deref().unwrap_or("").trim().is_empty();
    unnamed && matches!(n.ctype.as_str(), "Pane" | "Group" | "Custom" | "Window")
}

fn matches(n: &Node, q: &Query, role: Option<&str>) -> bool {
    if !q.offscreen && n.offscreen {
        return false;
    }
    if let Some(role) = role {
        if !n.ctype.eq_ignore_ascii_case(role) {
            return false;
        }
    }
    if let Some(name) = q.name.as_deref() {
        if !contains_ci(&n.name, name) {
            return false;
        }
    }
    if let Some(aid) = q.aid.as_deref() {
        if !contains_ci(&n.aid, aid) {
            return false;
        }
    }
    if let Some(class) = q.class.as_deref() {
        if !contains_ci(&n.class, class) {
            return false;
        }
    }
    if let Some(text) = q.text.as_deref() {
        let value = n.value.as_deref().unwrap_or("");
        if !contains_ci(&n.name, text) && !contains_ci(value, text) {
            return false;
        }
    }
    if q.interactive && !is_interactive(&n.ctype) {
        return false;
    }
    true
}

/// Filter a walked tree. Returns the number of matches and the limited slice;
/// `matched > shown.len()` is the truncation signal the caller prints.
pub fn select<'a>(tree: &'a Tree, q: &Query) -> (usize, Vec<&'a Node>) {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let role = q.role.as_deref().map(normalize_role);
    let explicit = q.explicit();
    let mut matched = 0usize;
    let mut shown: Vec<&Node> = Vec::new();
    for n in &tree.nodes {
        if !matches(n, q, role.as_deref()) {
            continue;
        }
        if !q.all && !explicit && noise(n) {
            continue;
        }
        matched += 1;
        if shown.len() < limit {
            shown.push(n);
        }
    }
    (matched, shown)
}

fn clean(s: &str) -> String {
    s.replace(['\r', '\n', '\t'], " ").replace('"', "'")
}

pub fn clip(s: &str, max: usize) -> String {
    let cleaned = clean(s);
    if cleaned.chars().count() <= max {
        return cleaned;
    }
    let mut out: String = cleaned.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn role_label(ctype: &str) -> String {
    ctype.to_ascii_lowercase()
}

/// One element, one line:
/// `12 button "Save" @[100,200,80,24] value="…" on selected disabled`.
pub fn line(n: &Node) -> String {
    let mut s = format!(
        "{} {} \"{}\" @[{},{},{},{}]",
        n.i,
        role_label(&n.ctype),
        clip(&n.name, NAME_CLIP),
        n.rect[0],
        n.rect[1],
        n.rect[2],
        n.rect[3]
    );
    if let Some(v) = n.value.as_deref().filter(|v| !v.trim().is_empty()) {
        s.push_str(&format!(" value=\"{}\"", clip(v, VALUE_CLIP)));
    }
    if let Some(t) = n.toggle.as_deref() {
        s.push_str(&format!(" {t}"));
    }
    if n.selected == Some(true) {
        s.push_str(" selected");
    }
    match n.expanded.as_deref() {
        Some("expanded") => s.push_str(" expanded"),
        Some("collapsed") => s.push_str(" collapsed"),
        _ => {}
    }
    if n.disabled {
        s.push_str(" disabled");
    }
    if n.offscreen {
        s.push_str(" offscreen");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uia::Tree;

    fn node(i: usize, ctype: &str, name: &str) -> Node {
        Node {
            i,
            ctype: ctype.into(),
            name: name.into(),
            value: None,
            class: String::new(),
            aid: String::new(),
            rect: [10, 20, 30, 40],
            disabled: false,
            offscreen: false,
            ctl: true,
            rid: vec![1, i as i32],
            pa: None,
            ri: 0,
            toggle: None,
            selected: None,
            expanded: None,
            range: None,
            role: None,
            patterns: Vec::new(),
        }
    }

    fn tree(nodes: Vec<Node>) -> Tree {
        Tree { nodes, sig: "sig".into(), truncated: false, errors: 0, last_error: None }
    }

    #[test]
    fn aliases_map_to_control_types() {
        assert_eq!(normalize_role("menu item"), "MenuItem");
        assert_eq!(normalize_role("Textbox"), "Edit");
        assert_eq!(normalize_role("dropdown"), "ComboBox");
        assert_eq!(normalize_role("BUTTON"), "Button");
        assert_eq!(normalize_role("custom-thing"), "custom-thing");
    }

    #[test]
    fn unnamed_panes_are_noise_unless_asked_for() {
        let t = tree(vec![
            node(0, "Window", "Notepad"),
            node(1, "Pane", ""),
            node(2, "Button", "Save"),
            node(3, "Button", ""),
        ]);
        let (matched, shown) = select(&t, &Query::default());
        assert_eq!(matched, 3, "the unnamed pane is dropped");
        assert_eq!(shown.len(), 3);
        let mut q = Query::default();
        q.role = Some("pane".into());
        let (matched, shown) = select(&t, &q);
        assert_eq!((matched, shown.len()), (1, 1));
    }

    #[test]
    fn interactive_filter_and_limit() {
        let t = tree(vec![
            node(0, "Text", "hello"),
            node(1, "Button", "one"),
            node(2, "Edit", "field"),
            node(3, "Button", "two"),
        ]);
        let mut q = Query { interactive: true, limit: Some(2), ..Query::default() };
        let (matched, shown) = select(&t, &q);
        assert_eq!(matched, 3);
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[0].name, "one");
        q.name = Some("TWO".into());
        let (matched, shown) = select(&t, &q);
        assert_eq!(matched, 1);
        assert_eq!(shown[0].i, 3);
    }

    #[test]
    fn offscreen_is_excluded_by_default() {
        let mut hidden = node(1, "Button", "hidden");
        hidden.offscreen = true;
        let t = tree(vec![node(0, "Button", "shown"), hidden]);
        let (matched, _) = select(&t, &Query::default());
        assert_eq!(matched, 1);
        let (matched, _) = select(&t, &Query { offscreen: true, ..Query::default() });
        assert_eq!(matched, 2);
    }

    #[test]
    fn lines_stay_short_and_escape_quotes() {
        let mut n = node(7, "Button", "a \"quoted\"\nname");
        n.value = Some("v".repeat(200));
        n.toggle = Some("on".into());
        n.disabled = true;
        let s = line(&n);
        assert!(s.starts_with("7 button \"a 'quoted' name\" @[10,20,30,40]"));
        assert!(s.contains("value=\""));
        assert!(s.ends_with("on disabled"));
        assert!(s.chars().count() < 200, "{s}");
    }
}
