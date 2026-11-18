//! Файл состояния окна rustam: то, чем владеет только само окно.
//!
//! Единственный владелец файла — [`Store`]. Запись только при изменении, целиком, через временный
//! файл и переименование. Файл, который не разбирается (в том числе `version` новее известной),
//! не перезаписывается молча, а уходит в `<имя>.bad-<unix-секунды>`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Известная версия формата файла.
pub const VERSION: u32 = 1;

/// Состояние окна; каждое поле при чтении имеет значение по умолчанию.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct WindowState {
    pub version: u32,
    pub project_width: f32,
    pub session_width: f32,
    pub collapsed: [bool; 4],
    /// Колонка проектов свёрнута в рейку (`project_width` — её полная ширина, к которой она возвращается).
    pub project_folded: bool,
    /// То же для колонки сессий.
    pub session_folded: bool,
    /// Панель проектов спрятана целиком (F9).
    pub projects_hidden: bool,
    pub selected_project: Option<PathBuf>,
    /// Вкладки в порядке появления.
    pub tabs: Vec<Tab>,
    /// Проект → идентификатор выбранной сессии rustam.
    pub selected_tab: BTreeMap<PathBuf, String>,
    /// Имя проекта → последний выданный N имени запуска `проект-rN`.
    pub name_counters: BTreeMap<String, u32>,
}

impl Default for WindowState {
    fn default() -> Self {
        WindowState {
            version: VERSION,
            project_width: 234.0,
            session_width: 173.0,
            collapsed: [false, false, false, true],
            project_folded: false,
            session_folded: false,
            projects_hidden: false,
            selected_project: None,
            tabs: Vec::new(),
            selected_tab: BTreeMap::new(),
            name_counters: BTreeMap::new(),
        }
    }
}

/// Одна вкладка: сессия rustam, открытая в проекте.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Tab {
    pub session: String,
    pub project: PathBuf,
    pub launch_name: String,
    pub program: String,
    pub claude_session_id: Option<String>,
}

/// `$XDG_STATE_HOME/rustam/window.json` (нет переменной — `~/.local/state`); с именем экземпляра —
/// `…/rustam/window-<имя>.json`. Имя: `[A-Za-z0-9_]+`, иначе ошибка.
pub fn state_path(
    instance: Option<&str>,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf, String> {
    let file = match instance {
        None => "window.json".to_string(),
        Some(name) => {
            let valid = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid {
                return Err(format!(
                    "недопустимое имя экземпляра {name:?}: разрешены только буквы A-Z a-z, цифры и «_»"
                ));
            }
            format!("window-{name}.json")
        }
    };
    let base = match env("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = env("HOME")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "нет ни XDG_STATE_HOME, ни HOME".to_string())?;
            PathBuf::from(home).join(".local/state")
        }
    };
    Ok(base.join("rustam").join(file))
}

fn serialize(state: &WindowState) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(state).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

fn parse(bytes: &[u8]) -> Result<WindowState, String> {
    let state: WindowState = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if state.version > VERSION {
        return Err(format!(
            "файл версии {} новее известной версии {VERSION}",
            state.version
        ));
    }
    Ok(state)
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("window.json"));
    name.push(suffix);
    path.with_file_name(name)
}

/// Единственный владелец файла состояния.
pub struct Store {
    path: PathBuf,
    state: WindowState,
    /// Байты последней записи (или прочитанного/умолчательного состояния).
    last: Vec<u8>,
}

impl Store {
    /// Читает файл. Нет файла — состояние по умолчанию. Файл не разбирается — он переименовывается в
    /// `<имя>.bad-<unix-секунды>` (ничего не удаляется), состояние по умолчанию, а текст ошибки
    /// отдаётся вторым значением, чтобы окно показало его владельцу.
    pub fn open(path: PathBuf) -> (Store, Option<String>) {
        let default = WindowState::default();
        let default_bytes = serialize(&default);
        let make = |state: WindowState, last: Vec<u8>| Store {
            path: path.clone(),
            state,
            last,
        };
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (make(default, default_bytes), None),
            Err(e) => {
                let msg = format!("не удалось прочитать {}: {e}", path.display());
                return (make(default, default_bytes), Some(msg));
            }
        };
        match parse(&bytes) {
            Ok(state) => {
                let last = serialize(&state);
                (make(state, last), None)
            }
            Err(why) => {
                let secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let bad = sibling(&path, &format!(".bad-{secs}"));
                let msg = match fs::rename(&path, &bad) {
                    Ok(()) => format!(
                        "файл состояния {} не разобран ({why}); он сохранён как {}",
                        path.display(),
                        bad.display()
                    ),
                    Err(e) => format!(
                        "файл состояния {} не разобран ({why}); переименовать в {} не удалось: {e}",
                        path.display(),
                        bad.display()
                    ),
                };
                (make(default, default_bytes), Some(msg))
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn state(&self) -> &WindowState {
        &self.state
    }

    /// Меняет состояние и записывает файл, только если сериализованные байты отличаются от последней
    /// записи. Возвращает, была ли запись. Запись: каталог создаётся, временный файл рядом
    /// (`<имя>.tmp-<pid>`), `fsync`, `rename` поверх. Если запись не удалась, изменение остаётся в
    /// памяти, а следующий `update` повторит запись.
    pub fn update(&mut self, change: impl FnOnce(&mut WindowState)) -> io::Result<bool> {
        change(&mut self.state);
        let bytes = serialize(&self.state);
        if bytes == self.last {
            return Ok(false);
        }
        self.write(&bytes)?;
        self.last = bytes;
        Ok(true)
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let tmp = sibling(&self.path, &format!(".tmp-{}", std::process::id()));
        let result = (|| {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&tmp, &self.path)
        })();
        if result.is_err() {
            // Свой временный файл с точным именем; ошибку уборки не маскируем под основную.
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// Следующее имя запуска `"<проект>-r<N>"`: счётчик проекта +1 и запись в файл.
    pub fn next_launch_name(&mut self, project_name: &str) -> io::Result<String> {
        let mut n = 0;
        self.update(|s| {
            let counter = s.name_counters.entry(project_name.to_string()).or_insert(0);
            *counter += 1;
            n = *counter;
        })?;
        Ok(format!("{project_name}-r{n}"))
    }

    /// Вкладка появилась (или изменилась: тот же `session` — запись заменяется на месте).
    pub fn put_tab(&mut self, tab: Tab) -> io::Result<bool> {
        self.update(|s| match s.tabs.iter_mut().find(|t| t.session == tab.session) {
            Some(slot) => *slot = tab,
            None => s.tabs.push(tab),
        })
    }

    pub fn remove_tab(&mut self, session: &str) -> io::Result<bool> {
        self.update(|s| s.tabs.retain(|t| t.session != session))
    }
}

/// Сверка после старта окна: `live` — идентификаторы живых единиц. Возвращает вкладки файла,
/// разделённые на живые и умершие (умершие остаются в файле: их показывают карточкой, пока
/// владелец не закроет).
pub fn split_tabs<'a>(tabs: &'a [Tab], live: &BTreeSet<String>) -> (Vec<&'a Tab>, Vec<&'a Tab>) {
    tabs.iter().partition(|t| live.contains(&t.session))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rustam-state-test-{}-{name}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn tab(session: &str, program: &str) -> Tab {
        Tab {
            session: session.into(),
            project: PathBuf::from("/p"),
            launch_name: "p-r1".into(),
            program: program.into(),
            claude_session_id: None,
        }
    }

    #[test]
    fn missing_file_gives_defaults() {
        let path = dir("missing").join("window.json");
        let (store, err) = Store::open(path.clone());
        assert!(err.is_none());
        assert_eq!(store.state(), &WindowState::default());
        assert!(!path.exists());
    }

    #[test]
    fn update_without_change_does_not_write() {
        let path = dir("nochange").join("window.json");
        let (mut store, _) = Store::open(path.clone());
        assert!(store.update(|s| s.project_width = 300.0).unwrap());
        let before = fs::metadata(&path).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(!store.update(|s| s.project_width = 300.0).unwrap());
        let after = fs::metadata(&path).unwrap();
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
        assert_eq!(before.ino(), after.ino());
    }

    #[test]
    fn change_is_written_and_reopens_equal() {
        let d = dir("change");
        let path = d.join("sub").join("window.json");
        let (mut store, _) = Store::open(path.clone());
        let wrote = store
            .update(|s| {
                s.session_width = 200.5;
                s.collapsed[0] = true;
                s.selected_project = Some(PathBuf::from("/x"));
                s.selected_tab.insert(PathBuf::from("/x"), "s1".into());
            })
            .unwrap();
        assert!(wrote);
        assert!(path.exists());
        let leftovers = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .count();
        assert_eq!(leftovers, 0);
        let (again, err) = Store::open(path);
        assert!(err.is_none());
        assert_eq!(again.state(), store.state());
    }

    fn bad_file_case(name: &str, content: &str) {
        let d = dir(name);
        let path = d.join("window.json");
        fs::write(&path, content).unwrap();
        let (store, err) = Store::open(path.clone());
        assert!(!err.expect("ошибка должна быть").is_empty());
        assert_eq!(store.state(), &WindowState::default());
        assert!(!path.exists());
        let bad: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("window.json.bad-"))
            .collect();
        assert_eq!(bad.len(), 1);
        assert_eq!(fs::read_to_string(bad[0].path()).unwrap(), content);
    }

    #[test]
    fn broken_file_goes_to_bad() {
        bad_file_case("broken", "{ не json");
    }

    #[test]
    fn newer_version_goes_to_bad() {
        bad_file_case("newer", "{\"version\": 2, \"project_width\": 10.0}");
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let path = dir("unknown").join("window.json");
        fs::write(&path, "{\"version\":1,\"future\":[1,2],\"project_width\":111.0}").unwrap();
        let (store, err) = Store::open(path);
        assert!(err.is_none());
        assert_eq!(store.state().project_width, 111.0);
        assert_eq!(store.state().session_width, 173.0);
    }

    #[test]
    fn launch_names_count_and_survive_reopen() {
        let path = dir("names").join("window.json");
        let (mut store, _) = Store::open(path.clone());
        assert_eq!(store.next_launch_name("p").unwrap(), "p-r1");
        assert_eq!(store.next_launch_name("p").unwrap(), "p-r2");
        assert_eq!(store.next_launch_name("q").unwrap(), "q-r1");
        let (mut again, _) = Store::open(path);
        assert_eq!(again.next_launch_name("p").unwrap(), "p-r3");
        assert_eq!(again.next_launch_name("q").unwrap(), "q-r2");
    }

    #[test]
    fn put_and_remove_tab() {
        let path = dir("tabs").join("window.json");
        let (mut store, _) = Store::open(path);
        assert!(store.put_tab(tab("s1", "claude")).unwrap());
        assert!(!store.put_tab(tab("s1", "claude")).unwrap());
        assert!(store.put_tab(tab("s1", "codex")).unwrap());
        assert_eq!(store.state().tabs.len(), 1);
        assert_eq!(store.state().tabs[0].program, "codex");
        assert!(store.put_tab(tab("s2", "claude")).unwrap());
        assert!(store.remove_tab("s1").unwrap());
        assert!(!store.remove_tab("s1").unwrap());
        assert_eq!(store.state().tabs.len(), 1);
        assert_eq!(store.state().tabs[0].session, "s2");
    }

    #[test]
    fn split_tabs_by_live_set() {
        let tabs = vec![tab("a", "x"), tab("b", "x"), tab("c", "x")];
        let live: BTreeSet<String> = ["a".to_string(), "c".to_string()].into();
        let (alive, dead) = split_tabs(&tabs, &live);
        assert_eq!(alive.iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), ["a", "c"]);
        assert_eq!(dead.iter().map(|t| t.session.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn state_path_cases() {
        let xdg = |k: &str| (k == "XDG_STATE_HOME").then(|| OsString::from("/s"));
        assert_eq!(state_path(None, &xdg).unwrap(), PathBuf::from("/s/rustam/window.json"));
        assert_eq!(
            state_path(Some("test_1"), &xdg).unwrap(),
            PathBuf::from("/s/rustam/window-test_1.json")
        );
        let home = |k: &str| (k == "HOME").then(|| OsString::from("/h"));
        assert_eq!(
            state_path(None, &home).unwrap(),
            PathBuf::from("/h/.local/state/rustam/window.json")
        );
        assert!(state_path(Some("a/b"), &xdg).is_err());
        assert!(state_path(Some("a-b"), &xdg).is_err());
        assert!(state_path(Some(""), &xdg).is_err());
    }
}
