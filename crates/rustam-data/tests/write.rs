use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use rustam_data::{
    load::{load_readonly, Paths},
    write::{access, real_config_dir, Access, Registry, Why},
};

fn sandbox(name: &str) -> (PathBuf, Paths) {
    let root = std::env::temp_dir().join(format!("rustam-t31-{}-{name}", std::process::id()));
    let paths = Paths { config: root.join("cfg").join("claude-hub"), cache: root.join("cache").join("claude-hub"), claude: root.join("claude") };
    fs::create_dir_all(&paths.config).unwrap();
    fs::create_dir_all(&paths.cache).unwrap();
    fs::create_dir_all(paths.claude.join("projects")).unwrap();
    fs::create_dir_all(paths.claude.join("sessions")).unwrap();
    (root, paths)
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (u64, Option<SystemTime>)> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(snapshot(&path));
        } else {
            let meta = fs::metadata(&path).unwrap();
            files.insert(path, (meta.len(), meta.modified().ok()));
        }
    }
    files
}

fn project_dir(root: &Path, name: &str) -> PathBuf {
    let dir = root.join("work").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(dir).unwrap()
}

fn find<'a>(loaded: &'a rustam_data::load::Loaded, path: &Path) -> &'a rustam_data::store::Project {
    loaded.projects.iter().find(|p| p.path == path).unwrap_or_else(|| panic!("project {} not listed", path.display()))
}

#[test]
fn access_rule() {
    let real = real_config_dir().expect("home from passwd");
    let (root, copy) = sandbox("access");
    let real_paths = Paths { config: real.clone(), cache: copy.cache.clone(), claude: copy.claude.clone() };
    assert!(matches!(access(&real_paths, false), Access::Denied(phrase) if !phrase.is_empty()));
    assert_eq!(access(&real_paths, true), Access::Granted(Why::Owner));
    assert_eq!(access(&copy, false), Access::Granted(Why::Copy));
    assert_eq!(access(&copy, true), Access::Granted(Why::Copy));
    // a path that reaches the real folder through `..` is still the real folder
    let around = Paths { config: root.join("..").join(root.file_name().unwrap()).join("cfg").join("claude-hub"), ..copy.clone() };
    assert_eq!(access(&around, false), Access::Granted(Why::Copy));
}

#[test]
fn denied_open_changes_nothing() {
    let (root, paths) = sandbox("denied");
    fs::write(paths.config.join("projects.json"), b"{}").unwrap();
    fs::write(paths.config.join("config.toml"), b"").unwrap();
    let before = snapshot(&root);
    let denied = Access::Denied("нельзя");
    match Registry::open(&paths, &denied) {
        Err(phrase) => assert_eq!(phrase, "нельзя"),
        Ok(_) => panic!("open must fail when access is denied"),
    }
    assert_eq!(snapshot(&root), before);
}

#[test]
fn writes_on_a_copy_are_seen_by_the_readonly_chain() {
    let (root, paths) = sandbox("copy");
    let alpha = project_dir(&root, "alpha");
    let beta = project_dir(&root, "beta");

    // `Store::load` takes the folders from the environment: this one test sets it, in order, and puts it back.
    let keep: Vec<_> = ["XDG_CONFIG_HOME", "XDG_CACHE_HOME", "CLAUDE_HUB_CLAUDE_DIR"].iter().map(|k| (*k, std::env::var_os(k))).collect();
    std::env::set_var("XDG_CONFIG_HOME", root.join("cfg"));
    std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
    std::env::set_var("CLAUDE_HUB_CLAUDE_DIR", &paths.claude);

    // a process whose environment points elsewhere than `paths` is refused
    let other = Paths { config: root.join("elsewhere").join("claude-hub"), ..paths.clone() };
    let granted = access(&other, false);
    assert_eq!(granted, Access::Granted(Why::Copy));
    assert!(Registry::open(&other, &granted).is_err_and(|e| e.contains("не тот")));

    let granted = access(&paths, false);
    assert_eq!(granted, Access::Granted(Why::Copy));
    let mut registry = Registry::open(&paths, &granted).expect("open on a copy");

    registry.register_project(&alpha).unwrap();
    registry.register_project(&beta).unwrap();
    let loaded = load_readonly(&paths);
    assert!(loaded.registry_unreadable.is_none());
    assert!(!find(&loaded, &alpha).pinned);

    registry.set_pinned(&alpha, true).unwrap();
    registry.set_pinned(&beta, true).unwrap();
    let loaded = load_readonly(&paths);
    assert!(find(&loaded, &alpha).pinned && find(&loaded, &beta).pinned);
    assert!(find(&loaded, &alpha).pin_order < find(&loaded, &beta).pin_order);

    registry.move_pinned(&beta, 0).unwrap();
    let loaded = load_readonly(&paths);
    assert!(find(&loaded, &beta).pin_order < find(&loaded, &alpha).pin_order);

    registry.set_pinned(&alpha, false).unwrap();
    let loaded = load_readonly(&paths);
    assert!(!find(&loaded, &alpha).pinned);
    assert!(find(&loaded, &beta).pinned);

    registry.set_archived(&alpha, true).unwrap();
    assert!(find(&load_readonly(&paths), &alpha).archived);
    registry.set_archived(&alpha, false).unwrap();
    assert!(!find(&load_readonly(&paths), &alpha).archived);

    registry.set_title(&alpha, Some("Альфа".into())).unwrap();
    assert_eq!(find(&load_readonly(&paths), &alpha).title.as_deref(), Some("Альфа"));
    registry.set_title(&alpha, None).unwrap();
    assert_eq!(find(&load_readonly(&paths), &alpha).title, None);

    registry.set_icon(&alpha, Some("star".into())).unwrap();
    assert_eq!(find(&load_readonly(&paths), &alpha).icon.as_deref(), Some("star"));
    registry.set_icon(&alpha, None).unwrap();
    assert_eq!(find(&load_readonly(&paths), &alpha).icon, None);

    registry.set_summary(&alpha, "Сводка про альфу".into()).unwrap();
    assert_eq!(find(&load_readonly(&paths), &alpha).summary, "Сводка про альфу");
    // A generated summary (`apply_generated_summary`): the owner's text is never replaced, the generated one goes in front.
    assert!(registry.apply_generated_summary(&alpha, "Сводка про альфу", "Сгенерировано").unwrap());
    assert_eq!(find(&load_readonly(&paths), &alpha).summary, "Сгенерировано\n\nСводка про альфу");
    // An empty field gives way, and then a generated text still shown as stored gives way to the next one ...
    assert!(!registry.apply_generated_summary(&alpha, "", "Второе").unwrap());
    assert!(!registry.apply_generated_summary(&alpha, "Второе", "Третье").unwrap());
    assert_eq!(find(&load_readonly(&paths), &alpha).summary, "Третье");
    // ... but not a field the owner typed in while Claude was writing.
    assert!(registry.apply_generated_summary(&alpha, "Третье и моё", "Четвёртое").unwrap());
    assert_eq!(find(&load_readonly(&paths), &alpha).summary, "Четвёртое\n\nТретье и моё");

    registry.touch_opened(&alpha).unwrap();
    assert!(find(&load_readonly(&paths), &alpha).last_opened.is_some());

    registry.set_session_name("sess-1", "первая".into()).unwrap();
    registry.record_started_name(&alpha, "alpha-7").unwrap();
    let raw: serde_json::Value = serde_json::from_slice(&fs::read(paths.config.join("projects.json")).unwrap()).unwrap();
    assert_eq!(raw["session_names"]["sess-1"], "первая");
    let counter = raw["projects"][alpha.to_str().unwrap()]["session_counter"].as_u64();
    assert_eq!(counter, Some(7));

    for (key, value) in keep {
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
}
