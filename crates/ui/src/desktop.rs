//! XDG application discovery for the default launcher.
//!
//! This module deliberately follows the same source as `rofi`: `.desktop`
//! entries below `XDG_DATA_HOME`/`XDG_DATA_DIRS`. It only reads data; launching
//! is delegated to the same detached spawn helper as `wm.exec`.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

/// One parsed `[Desktop Entry]` that should appear in the launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DesktopApp {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub icon: Option<String>,
    pub exec: Vec<String>,
    pub terminal: bool,
    pub keywords: Vec<String>,
    pub categories: Vec<String>,
}

/// A `DesktopApp` plus launch-history scoring data.
#[derive(Clone, Debug)]
pub(crate) struct AppSnapshot {
    pub app: DesktopApp,
    pub launch_count: u64,
    pub last_launch_age: u64,
    pub icon_image: Option<String>,
}

/// Decoded launcher icon, resized to a stable size before upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Usage {
    count: u64,
    last: u64,
}

/// Lazy XDG application index and its persistent frecency history.
#[derive(Debug)]
pub(crate) struct AppIndex {
    apps: OnceCell<Vec<DesktopApp>>,
    icon_paths: OnceCell<HashMap<String, PathBuf>>,
    usage: RefCell<HashMap<String, Usage>>,
    history_path: Option<PathBuf>,
}

impl AppIndex {
    pub(crate) fn new(history_path: Option<PathBuf>) -> Self {
        let usage = history_path
            .as_deref()
            .map(load_history)
            .unwrap_or_default();
        Self {
            apps: OnceCell::new(),
            icon_paths: OnceCell::new(),
            usage: RefCell::new(usage),
            history_path,
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<AppSnapshot> {
        let now = now_seconds();
        let icons = self.icon_paths();
        self.entries()
            .iter()
            .map(|app| {
                let usage = self
                    .usage
                    .borrow()
                    .get(&app.id)
                    .copied()
                    .unwrap_or_default();
                AppSnapshot {
                    app: app.clone(),
                    launch_count: usage.count,
                    last_launch_age: if usage.last == 0 {
                        0
                    } else {
                        now.saturating_sub(usage.last)
                    },
                    icon_image: icons
                        .contains_key(&app.id)
                        .then(|| format!("app-icon:{}", app.id)),
                }
            })
            .collect()
    }

    /// Every resolvable app icon, decoded once and resized for the launcher.
    pub(crate) fn icon_images(&self) -> Vec<(String, AppIcon)> {
        let mut out = Vec::new();
        for (id, path) in self.icon_paths() {
            match decode_icon(path) {
                Ok(icon) => out.push((id.clone(), icon)),
                Err(error) => eprintln!("launcher: cannot load icon {}: {error}", path.display()),
            }
        }
        out.sort_by(|left, right| left.0.cmp(&right.0));
        out
    }

    pub(crate) fn find(&self, id: &str) -> Option<DesktopApp> {
        self.entries().iter().find(|app| app.id == id).cloned()
    }

    pub(crate) fn record(&self, id: &str) {
        let now = now_seconds();
        {
            let mut usage = self.usage.borrow_mut();
            let entry = usage.entry(id.to_owned()).or_default();
            entry.count = entry.count.saturating_add(1);
            entry.last = now;
        }
        if let Some(path) = &self.history_path
            && let Err(error) = save_history(path, &self.usage.borrow())
        {
            eprintln!("launcher: cannot save history {}: {error}", path.display());
        }
    }

    fn entries(&self) -> &[DesktopApp] {
        self.apps.get_or_init(scan_system)
    }

    fn icon_paths(&self) -> &HashMap<String, PathBuf> {
        self.icon_paths.get_or_init(|| {
            let index = scan_icon_index();
            let mut resolved = HashMap::new();
            for app in self.entries() {
                for candidate in icon_candidates(app) {
                    if let Some(path) = index.get(&candidate.to_lowercase()) {
                        resolved.insert(app.id.clone(), path.clone());
                        break;
                    }
                }
            }
            resolved
        })
    }
}

/// Candidate icon names, most specific first.
fn icon_candidates(app: &DesktopApp) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut push = |name: &str| {
        let name = name.trim();
        if !name.is_empty() && !candidates.iter().any(|item| item == name) {
            candidates.push(name.to_owned());
        }
    };
    if let Some(icon) = app.icon.as_deref() {
        push(icon);
        if let Some((_, tail)) = icon.rsplit_once('.') {
            push(tail);
        }
        if let Some((_, tail)) = icon.rsplit_once('-') {
            push(tail);
        }
    }
    let id = app.id.rsplit('/').next().unwrap_or(&app.id);
    if let Some((_, tail)) = id.rsplit_once('.') {
        push(tail);
    }
    push(id);
    push(&app.name);
    candidates
}

/// Walks icon-theme roots once and prefers the 48/64 px PNG for each name.
fn scan_icon_index() -> HashMap<String, PathBuf> {
    let mut index = HashMap::new();
    for root in icon_roots() {
        collect_icons(&root, 0, &mut index);
    }
    index
}

fn icon_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for data in data_dirs() {
        roots.push(data.join("icons"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        roots.push(PathBuf::from(home).join(".icons"));
    }
    roots.push(PathBuf::from("/usr/share/pixmaps"));
    roots
}

fn collect_icons(dir: &Path, depth: usize, index: &mut HashMap<String, PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_icons(&path, depth + 1, index);
            continue;
        }
        if path.extension().and_then(|value| value.to_str()) != Some("png") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let key = stem.to_lowercase();
        let rank = icon_rank(&path);
        if index
            .get(&key)
            .is_none_or(|existing| rank < icon_rank(existing))
        {
            index.insert(key, path);
        }
    }
}

fn icon_rank(path: &Path) -> u8 {
    let text = path.to_string_lossy();
    if text.contains("48x48") || text.contains("/48/") {
        0
    } else if text.contains("64x64") || text.contains("/64/") {
        1
    } else if text.contains("32x32") || text.contains("/32/") {
        2
    } else if text.contains("128x128") || text.contains("/128/") {
        3
    } else if text.contains("256x256") || text.contains("/256/") {
        4
    } else {
        5
    }
}

fn decode_icon(path: &Path) -> Result<AppIcon, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    let image = image::load_from_memory(&bytes)
        .map_err(|error| error.to_string())?
        .to_rgba8();
    let resized = image::imageops::resize(&image, 48, 48, image::imageops::FilterType::Lanczos3);
    Ok(AppIcon {
        width: 48,
        height: 48,
        pixels: resized.into_raw(),
    })
}

/// Scans every XDG data directory in precedence order.
fn scan_system() -> Vec<DesktopApp> {
    scan_dirs(&data_dirs(), &locale_candidates())
}

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        dirs.push(PathBuf::from(home));
    } else if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        dirs.push(PathBuf::from(home).join(".local/share"));
    }
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || "/usr/local/share:/usr/share".to_owned(),
            |value| value.to_string_lossy().into_owned(),
        );
    for dir in data_dirs.split(':').filter(|dir| !dir.is_empty()) {
        dirs.push(PathBuf::from(dir));
    }
    dirs
}

fn locale_candidates() -> Vec<String> {
    let raw = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()));
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut out = vec![raw.clone()];
    let base = raw.split('.').next().unwrap_or(&raw);
    let base = base.split('@').next().unwrap_or(base);
    if !out.iter().any(|item| item == base) {
        out.push(base.to_owned());
    }
    let language = base.split('_').next().unwrap_or(base);
    if !out.iter().any(|item| item == language) {
        out.push(language.to_owned());
    }
    out
}

fn scan_dirs(roots: &[PathBuf], locales: &[String]) -> Vec<DesktopApp> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for root in roots {
        let applications = root.join("applications");
        if !applications.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_entries(&applications, &applications, 0, &mut files);
        files.sort();
        for (path, id) in files {
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(app) = parse_entry(&path, id, locales) {
                apps.push(app);
            }
        }
    }
    apps.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    apps
}

fn collect_entries(root: &Path, dir: &Path, depth: usize, out: &mut Vec<(PathBuf, String)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_dir() {
            collect_entries(root, &path, depth + 1, out);
            continue;
        }
        if !file_type.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("desktop")
        {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let Some(relative) = relative.to_str() else {
            continue;
        };
        let id = relative.trim_end_matches(".desktop").replace('/', "-");
        out.push((path, id));
    }
}

fn parse_entry(path: &Path, id: String, locales: &[String]) -> Option<DesktopApp> {
    let source = fs::read_to_string(path).ok()?;
    let mut in_desktop = false;
    let mut values = HashMap::new();
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        values
            .entry(key.trim().to_owned())
            .or_insert_with(|| value.trim().to_owned());
    }

    let entry_type = values.get("Type").map_or("Application", String::as_str);
    if entry_type != "Application" {
        return None;
    }
    if boolean(&values, "NoDisplay") || boolean(&values, "Hidden") {
        return None;
    }
    if !desktop_allowed(&values) {
        return None;
    }
    if let Some(try_exec) = values.get("TryExec").filter(|value| !value.is_empty())
        && !command_exists(try_exec)
    {
        return None;
    }

    let executable = values.get("Exec")?;
    if executable.trim().is_empty() {
        return None;
    }
    let name = localized(&values, "Name", locales)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| id.clone());
    let comment = localized(&values, "Comment", locales).unwrap_or_default();
    let icon = values
        .get("Icon")
        .filter(|value| !value.is_empty())
        .cloned();
    let exec = tokenize_exec(executable, &name, &id);
    if exec.is_empty() {
        return None;
    }

    Some(DesktopApp {
        id,
        name,
        comment,
        icon,
        exec,
        terminal: boolean(&values, "Terminal"),
        keywords: split_list(values.get("Keywords")),
        categories: split_list(values.get("Categories")),
    })
}

fn localized(values: &HashMap<String, String>, key: &str, locales: &[String]) -> Option<String> {
    for locale in locales {
        if let Some(value) = values.get(&format!("{key}[{locale}]")) {
            return Some(value.clone());
        }
    }
    values.get(key).cloned()
}

fn boolean(values: &HashMap<String, String>, key: &str) -> bool {
    values
        .get(key)
        .is_some_and(|value| value.eq_ignore_ascii_case("true") || value == "1")
}

fn split_list(value: Option<&String>) -> Vec<String> {
    value
        .map(|value| {
            value
                .split(';')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn desktop_allowed(values: &HashMap<String, String>) -> bool {
    let current = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let current: HashSet<&str> = current.split(':').filter(|item| !item.is_empty()).collect();
    let only = split_list(values.get("OnlyShowIn"));
    if !only.is_empty() && !only.iter().any(|item| current.contains(item.as_str())) {
        return false;
    }
    let not = split_list(values.get("NotShowIn"));
    !not.iter().any(|item| current.contains(item.as_str()))
}

fn command_exists(command: &str) -> bool {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let candidate = dir.join(command);
            candidate.is_file()
        })
    })
}

fn tokenize_exec(exec: &str, name: &str, id: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in exec.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        match character {
            '\\' if quote != Some('\'') => escaped = true,
            '"' | '\'' if quote.is_none() => quote = Some(character),
            character if Some(character) == quote => quote = None,
            character if character.is_whitespace() && quote.is_none() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    let mut out = Vec::new();
    for token in tokens {
        for expanded in expand_field_codes(&token, name, id) {
            if !expanded.is_empty() {
                out.push(expanded);
            }
        }
    }
    out
}

fn expand_field_codes(token: &str, name: &str, id: &str) -> Vec<String> {
    match token {
        "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => Vec::new(),
        "%i" => vec!["--icon".to_owned(), id.to_owned()],
        "%c" => vec![name.to_owned()],
        "%k" => vec![id.to_owned()],
        "%%" => vec!["%".to_owned()],
        _ => {
            let mut value = String::new();
            let mut chars = token.chars().peekable();
            while let Some(character) = chars.next() {
                if character != '%' {
                    value.push(character);
                    continue;
                }
                match chars.next() {
                    Some('%') => value.push('%'),
                    Some('c') => value.push_str(name),
                    Some('k') => value.push_str(id),
                    Some('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
                    Some(other) => {
                        value.push('%');
                        value.push(other);
                    }
                    None => value.push('%'),
                }
            }
            vec![value]
        }
    }
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn load_history(path: &Path) -> HashMap<String, Usage> {
    let Ok(source) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&source) else {
        return HashMap::new();
    };
    let Some(apps) = value.get("apps").and_then(Value::as_object) else {
        return HashMap::new();
    };
    let mut usage = HashMap::new();
    for (id, entry) in apps {
        let count = entry.get("count").and_then(Value::as_u64).unwrap_or(0);
        let last = entry.get("last").and_then(Value::as_u64).unwrap_or(0);
        if count > 0 || last > 0 {
            usage.insert(id.clone(), Usage { count, last });
        }
    }
    usage
}

fn save_history(path: &Path, usage: &HashMap<String, Usage>) -> std::io::Result<()> {
    let mut apps = Map::new();
    for (id, entry) in usage {
        apps.insert(
            id.clone(),
            json!({ "count": entry.count, "last": entry.last }),
        );
    }
    let value = json!({ "version": 1, "apps": apps });
    let bytes = serde_json::to_vec_pretty(&value)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ouroboroswm-desktop-{tag}-{}-{}",
            std::process::id(),
            now_seconds()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, source: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, source).unwrap();
    }

    #[test]
    fn icon_candidates_prefer_the_desktop_icon_and_fall_back_to_id_and_name() {
        let app = DesktopApp {
            id: "org.gnome.Nautilus".into(),
            name: "Files".into(),
            comment: String::new(),
            icon: Some("org.gnome.Nautilus".into()),
            exec: vec!["nautilus".into()],
            terminal: false,
            keywords: Vec::new(),
            categories: Vec::new(),
        };
        let candidates = icon_candidates(&app);
        assert_eq!(candidates[0], "org.gnome.Nautilus");
        assert!(candidates.contains(&"Nautilus".to_owned()));
        assert!(candidates.contains(&"Files".to_owned()));
    }

    #[test]
    fn parses_fields_exec_codes_and_terminal() {
        let root = temp_dir("parse");
        write(
            &root.join("applications/Test App.desktop"),
            "[Desktop Entry]\nType=Application\nName=Test App\nComment=Does things\nIcon=test\nExec=prog --open %f \"two words\" %U\nTerminal=true\nKeywords=one;two;\nCategories=Utility;\n",
        );
        let apps = scan_dirs(std::slice::from_ref(&root), &[]);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "Test App");
        assert_eq!(apps[0].name, "Test App");
        assert_eq!(apps[0].comment, "Does things");
        assert_eq!(apps[0].icon.as_deref(), Some("test"));
        assert_eq!(apps[0].exec, ["prog", "--open", "two words"]);
        assert!(apps[0].terminal);
        assert_eq!(apps[0].keywords, ["one", "two"]);
        assert_eq!(apps[0].categories, ["Utility"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn skips_hidden_nodisplay_and_non_applications() {
        let root = temp_dir("skip");
        write(
            &root.join("applications/hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=x\nHidden=true\n",
        );
        write(
            &root.join("applications/nodisplay.desktop"),
            "[Desktop Entry]\nType=Application\nName=No\nExec=x\nNoDisplay=true\n",
        );
        write(
            &root.join("applications/link.desktop"),
            "[Desktop Entry]\nType=Link\nName=Link\nExec=x\n",
        );
        let apps = scan_dirs(std::slice::from_ref(&root), &[]);
        assert!(apps.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn first_data_directory_wins_and_nested_ids_use_dashes() {
        let first = temp_dir("first");
        let second = temp_dir("second");
        let source = "[Desktop Entry]\nType=Application\nName=Shared\nExec=x\n";
        write(&first.join("applications/shared.desktop"), source);
        write(&second.join("applications/shared.desktop"), source);
        write(
            &first.join("applications/deep/tool.desktop"),
            "[Desktop Entry]\nType=Application\nName=Tool\nExec=x\n",
        );
        let apps = scan_dirs(&[first.clone(), second.clone()], &[]);
        assert_eq!(apps.len(), 2);
        assert!(apps.iter().any(|app| app.id == "shared"));
        assert!(apps.iter().any(|app| app.id == "deep-tool"));
        assert_eq!(
            apps.iter().find(|app| app.id == "shared").unwrap().name,
            "Shared"
        );
        fs::remove_dir_all(first).unwrap();
        fs::remove_dir_all(second).unwrap();
    }

    #[test]
    fn locale_specific_name_wins() {
        let root = temp_dir("locale");
        write(
            &root.join("applications/locale.desktop"),
            "[Desktop Entry]\nType=Application\nName=English\nName[de]=Deutsch\nExec=x\n",
        );
        let apps = scan_dirs(
            std::slice::from_ref(&root),
            &["de_DE".to_owned(), "de".to_owned()],
        );
        assert_eq!(apps[0].name, "Deutsch");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_round_trips_and_survives_bad_json() {
        let root = temp_dir("history");
        let path = root.join("launcher.json");
        let mut usage = HashMap::new();
        usage.insert("firefox".to_owned(), Usage { count: 3, last: 42 });
        save_history(&path, &usage).unwrap();
        let loaded = load_history(&path);
        assert_eq!(loaded["firefox"].count, 3);
        assert_eq!(loaded["firefox"].last, 42);

        fs::write(&path, "{not json").unwrap();
        assert!(load_history(&path).is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exec_field_codes_expand_and_percent_escape_works() {
        assert_eq!(
            tokenize_exec("app %i %c %k %% --x=%f", "Name", "id"),
            ["app", "--icon", "id", "Name", "id", "%", "--x="]
        );
    }
}
