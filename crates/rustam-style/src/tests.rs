use super::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_FOLDER: AtomicU64 = AtomicU64::new(0);

struct TestFolder(PathBuf);
impl TestFolder {
    fn new() -> Self {
        let sequence = NEXT_FOLDER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("rustam-style-test-{}-{sequence}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestFolder {
    fn drop(&mut self) { fs::remove_dir_all(&self.0).unwrap(); }
}

#[test]
fn built_in_matches_every_table_default() {
    let style = Style::builtin();
    for base in Base::ALL { assert_eq!(style.base(base), base.default(), "{base:?}"); }
    for role in Role::ALL { assert_eq!(style.color(role), role.default(), "{role:?}"); }
    assert_eq!(style.id(), "default");
    assert_eq!(style.name(), "Default");
    assert!(style.dir().is_none());
    assert_eq!(style.roundness(), 1.0);
}

#[test]
fn empty_and_starter_files_keep_every_default() {
    for text in ["", &starter("X")] {
        let (style, problems) = Style::from_text("x", text);
        assert!(problems.is_empty(), "{problems:?}");
        for role in Role::ALL { assert_eq!(style.color(role), role.default(), "{role:?}"); }
    }
}

#[test]
fn accent_only_changes_dependent_roles_and_keeps_alpha() {
    let (style, problems) = Style::from_text("x", "[base]\naccent = \"#FF0080\"\n");
    assert!(problems.is_empty());
    for role in Role::ALL {
        let depends = match role.relation() {
            Relation::Is(Base::Accent) => true,
            Relation::Mix(a, b) => a == Base::Accent || b == Base::Accent,
            _ => false,
        };
        if !depends { assert_eq!(style.color(role), role.default(), "{role:?}"); }
    }
    for role in [Role::Accent, Role::Hover, Role::Selected, Role::FocusRing] {
        assert_ne!(style.color(role), role.default(), "{role:?}");
    }
    assert_eq!(style.color(Role::FocusRing).a, 0x80);
}

#[test]
fn every_base_green_moves_every_derived_role_into_green_palette() {
    let mut text = String::new();
    for section in ["base", "terminal"] {
        text.push_str(&format!("[{section}]\n"));
        for base in Base::ALL.into_iter().filter(|b| b.section() == section) {
            text.push_str(&format!("{} = \"#00FF00\"\n", base.key()));
        }
    }
    let (style, problems) = Style::from_text("x", &text);
    assert!(problems.is_empty(), "{problems:?}");
    for role in Role::ALL {
        if role.relation() != Relation::Fixed {
            let color = style.color(role);
            assert!(color.g >= 200 && color.r <= 60, "{role:?}: {color:?}");
        }
    }
}

#[test]
fn explicit_role_wins_and_alpha_forms_are_distinct() {
    let (style, problems) = Style::from_text("x", "[base]\naccent = \"#FF0000\"\n[colors]\naccent = \"#ABC\"\nfocus_ring = \"#123456\"\nscrim = \"#11223344\"\n");
    assert!(problems.is_empty());
    assert_eq!(style.color(Role::Accent), opaque(0xAABBCC));
    assert_eq!(style.base(Base::Accent), opaque(0xFF0000));
    assert_eq!(style.color(Role::FocusRing), hex(0x12345680));
    assert_eq!(style.color(Role::Scrim), hex(0x11223344));
}

#[test]
fn terminal_background_sets_both_base_and_role() {
    let (style, problems) = Style::from_text("x", "[terminal]\nbackground = \"#FFFFFF\"\n");
    assert!(problems.is_empty());
    assert_eq!(style.base(Base::TerminalBackground), opaque(0xFFFFFF));
    assert_eq!(style.color(Role::TermBackground), opaque(0xFFFFFF));
    assert_eq!(style.color(Role::TermBarTrough), opaque(0xFFFFFF));
    assert_eq!(style.color(Role::TermCursor), Role::TermCursor.default());
}

#[test]
fn invalid_values_and_names_report_problems_without_stopping() {
    let text = "[colors]\nhover = \"#12\"\nhovr = \"#112233\"\n[shape]\nroundness = \"x\"\n[unknown]\nx = 1\n";
    let (style, problems) = Style::from_text("x", text);
    assert_eq!(problems.len(), 4, "{problems:?}");
    let messages: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert!(messages.contains(&"[colors] hover: \"#12\" is not a colour (#RGB, #RRGGBB or #RRGGBBAA)".into()));
    assert!(messages.contains(&"[colors] hovr: no such key".into()));
    assert!(messages.contains(&"[unknown]: no such section".into()));
    assert_eq!(style.roundness(), 1.0);
    let (style, problems) = Style::from_text("x", "[base\n");
    assert_eq!(problems.len(), 1);
    for role in Role::ALL { assert_eq!(style.color(role), role.default()); }
    let (style, problems) = Style::from_text("x", "[shape]\nroundness = 9\n");
    assert!(problems.is_empty());
    assert_eq!(style.roundness(), 3.0);
}

#[test]
fn alias_table_maps_old_key_without_problem() {
    let (style, problems) = Style::from_text_with_aliases("x", "[colors]\nhovr = \"#112233\"\n", &[("colors", "hovr", "hover")]);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(style.color(Role::Hover), opaque(0x112233));
}

#[test]
fn table_keys_are_unique_and_valid_with_only_two_intentional_overlaps() {
    let mut roles = HashSet::new();
    let mut bases = HashSet::new();
    for role in Role::ALL {
        assert!(valid_key(role.key()));
        assert!(roles.insert((role.section(), role.key())));
    }
    for base in Base::ALL {
        assert!(valid_key(base.key()));
        assert!(bases.insert((base.section(), base.key())));
    }
    let overlap: HashSet<_> = roles.intersection(&bases).copied().collect();
    assert_eq!(overlap, HashSet::from([("terminal", "background"), ("terminal", "text")]));
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

#[test]
fn load_reads_picture_bytes_and_reports_oversize() {
    let folder = TestFolder::new();
    fs::write(folder.0.join("style.toml"), "name = \"Pictures\"\n").unwrap();
    let (style, problems) = Style::load(&folder.0);
    assert!(problems.is_empty());
    assert!(Picture::ALL.into_iter().all(|p| style.picture(p).is_none()));
    fs::create_dir(folder.0.join("pictures")).unwrap();
    fs::write(folder.0.join("pictures/folder.svg"), b"<svg/>").unwrap();
    let (style, problems) = Style::load(&folder.0);
    assert!(problems.is_empty());
    assert_eq!(&*style.picture(Picture::Folder).unwrap(), b"<svg/>");
    assert!(Picture::ALL.into_iter().filter(|p| *p != Picture::Folder).all(|p| style.picture(p).is_none()));
    fs::write(folder.0.join("pictures/tray.png"), vec![0; 8 * 1024 * 1024 + 1]).unwrap();
    let (style, problems) = Style::load(&folder.0);
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].to_string(), "pictures/tray.png: larger than 8 MiB");
    assert!(style.picture(Picture::Tray).is_none());
}

#[test]
fn list_and_create_slug_suffix_and_sort() {
    let folder = TestFolder::new();
    assert!(list(&folder.0.join("absent")).is_empty());
    let first = create(&folder.0, "Rose! + Sky").unwrap();
    let second = create(&folder.0, "Rose! + Sky").unwrap();
    let third = create(&folder.0, "Amber").unwrap();
    let empty = create(&folder.0, "@@@").unwrap();
    assert_eq!(first.id, "rose-sky");
    assert_eq!(second.id, "rose-sky-2");
    assert_eq!(empty.id, "style");
    assert!(first.dir.join("pictures").is_dir());
    fs::create_dir(folder.0.join("not-a-style")).unwrap();
    let listed = list(&folder.0);
    assert_eq!(listed.len(), 4);
    assert_eq!(listed[0].id, empty.id);
    assert_eq!(listed[1].id, third.id);
    assert_eq!(listed[2].id, first.id);
    assert_eq!(listed[3].id, second.id);
}

#[test]
fn write_value_preserves_comments_and_order() {
    let folder = TestFolder::new();
    let file = folder.0.join("style.toml");
    fs::write(&file, "# heading\nname = \"X\"\n[colors]\n# hover = \"#000000\"\nhover = \"#111111\" # existing\n# tail\n").unwrap();
    write_value(&file, "colors", "hover", Some("\"#123456\"")).unwrap();
    write_value(&file, "font", "window", Some("\"Inter\"")).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("# heading\nname = \"X\""));
    assert!(text.contains("# hover = \"#000000\""));
    assert!(text.contains("hover = \"#123456\" # existing"), "the comment at the end of the line stays: {text}");
    // a bare #RRGGBB (as the settings palette gives it) is written as a string, and the comment stays again
    write_value(&file, "colors", "hover", Some("#654321")).unwrap();
    assert!(fs::read_to_string(&file).unwrap().contains("hover = \"#654321\" # existing"));
    assert!(text.contains("[font]\nwindow = \"Inter\""));
    write_value(&file, "colors", "hover", None).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("# hover = \"#000000\""));
    assert!(!text.lines().any(|line| line.starts_with("hover =")));
}

#[test]
fn set_is_thread_local_and_generation_increments() {
    let initial = generation();
    let (style, _) = Style::from_text("one", "[base]\naccent = \"#FF0000\"\n");
    set(style);
    assert_eq!(generation(), initial + 1);
    assert_eq!(Role::Accent.color(), opaque(0xFF0000));
    let other = std::thread::spawn(|| {
        assert_eq!(generation(), 0);
        assert_eq!(current().color(Role::Accent), Role::Accent.default());
        let (style, _) = Style::from_text("other", "[base]\naccent = \"#00FF00\"\n");
        set(style);
        (generation(), Role::Accent.color())
    }).join().unwrap();
    assert_eq!(other, (1, opaque(0x00FF00)));
    assert_eq!(Role::Accent.color(), opaque(0xFF0000));
    set(Style::builtin());
    assert_eq!(generation(), initial + 2);
}

#[test]
fn color_forms_and_family_indices() {
    assert_eq!(Color::parse(" #aBc "), Some(opaque(0xAABBCC)));
    assert_eq!(Color::parse("#12345678").unwrap().to_hex(), "#12345678");
    assert_eq!(Color::parse("#12"), None);
    assert_eq!(Role::ansi(16), Role::Ansi0);
    assert_eq!(Role::plate(9), Role::Plate1);
}

#[test]
fn residuals() {
    for role in Role::ALL {
        let default = role.default().rgb().map(f64::from);
        let residual = match role.relation() {
            Relation::Fixed => continue,
            Relation::Is(base) => {
                let anchor = base.default().rgb().map(f64::from);
                (0..3).map(|i| (default[i] - anchor[i]).abs()).fold(0.0, f64::max)
            }
            Relation::Mix(a, b) => {
                let a = a.default().rgb().map(f64::from);
                let b = b.default().rgb().map(f64::from);
                let delta = std::array::from_fn::<_, 3, _>(|i| b[i] - a[i]);
                let length: f64 = delta.iter().map(|d| d * d).sum();
                let t = if length == 0.0 { 0.0 } else {
                    (0..3).map(|i| (default[i] - a[i]) * delta[i]).sum::<f64>() / length
                }.clamp(0.0, 1.0);
                (0..3).map(|i| (default[i] - a[i] - t * delta[i]).abs()).fold(0.0, f64::max)
            }
        };
        println!("{} {:.2}", role.key(), residual);
    }
}

/// The rule the whole crate stands on, kept by a test: outside this crate no colour of the window is written as
/// numbers. A colour written so would stay the same under every style, and a user's style would show a patch of the
/// built-in look after an update. A new colour is a new line of the role table (`role_table!`), named where it is used
/// (`Role::X.color()`). What the scan takes for a colour and is none goes into `NOT_COLOURS` with its reason.
#[test]
fn no_colour_is_written_as_numbers_outside_this_crate() {
    /// (the end of the file's path, a piece of the line): numbers that are no colour.
    const NOT_COLOURS: &[(&str, &str)] = &[
        ("rustam-glyphs/src/drawing.rs", "[64,128,192]"),                              // the three densities of the shade glyphs
        ("rustam/src/app.rs", "[[1u8, 2, 3, 4], [0xF0, 0x0F, 0xAA, 0x55]]"),           // the stamps of a buffer check
        ("rustam/src/ui/settings_dialog.rs", "vec![0, 2, 1]"),                         // an order of fields
        ("rustam-term/src/lib.rs", "[0, 1, 2].map("),                                  // the three channels
    ];
    /// Files that are no part of the window a user sees.
    const NOT_THE_WINDOW: &[&str] = &["rustam/src/demo.rs"]; // the developer's animation demo
    fn number(token: &str) -> Option<u32> {
        let token = token.trim().trim_end_matches("u8");
        let value = match token.strip_prefix("0x") { Some(hex) => u32::from_str_radix(hex, 16).ok()?, None => token.parse().ok()? };
        (value <= 255).then_some(value)
    }
    fn numbers(list: &str) -> Option<Vec<u32>> { list.split(',').map(number).collect() }
    /// Why the line holds a colour written as numbers, or `None`.
    fn colour_in(line: &str) -> Option<&'static str> {
        let mut rest = line;
        while let Some(at) = rest.find("Color {") {
            let body = rest[at + 7..].split('}').next().unwrap_or("");
            let fields: Vec<&str> = body.split(',').map(str::trim).collect();
            let values: Option<Vec<u32>> = fields.iter().zip(["r:", "g:", "b:", "a:"]).map(|(field, name)| number(field.strip_prefix(name)?)).collect();
            if fields.len() == 4 && values.as_ref().is_some_and(|v| v.len() == 4 && v.iter().any(|&n| n != 0)) { return Some("a Color of numbers"); }
            if fields.first().and_then(|f| f.strip_prefix("r:")).and_then(number).is_some() && values.is_none() { return Some("a Color with a numeric channel"); }
            rest = &rest[at + 7..];
        }
        for name in ["rgba(", "rgb("] {
            let mut rest = line;
            while let Some(at) = rest.find(name) {
                let before = rest[..at].chars().next_back();
                let after = rest[at + name.len()..].trim_start().chars().next();
                if !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') && after.is_some_and(|c| c.is_ascii_digit()) { return Some("rgb(…) of numbers"); }
                rest = &rest[at + name.len()..];
            }
        }
        let mut rest = line;
        while let Some(at) = rest.find('[') {
            let inside = rest[at + 1..].split([']', '[']).next().unwrap_or("");
            if rest[at + 1 + inside.len()..].starts_with(']') && let Some(values) = numbers(inside) && (values.len() == 3 || values.len() == 4) && values.iter().any(|&n| n != 0) { return Some("an array of three or four numbers"); }
            rest = &rest[at + 1..];
        }
        None
    }
    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() { if name != "tests" && name != "target" { sources(&path, out); } }
            else if name.ends_with(".rs") && !name.contains("test") { out.push(path); }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the crates folder").to_path_buf();
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).expect("the crates folder").flatten() {
        if entry.file_name() != "rustam-style" { sources(&entry.path().join("src"), &mut files); }
    }
    files.sort();
    assert!(files.len() > 100, "the scan found the workspace's sources ({} files)", files.len());
    let mut found = Vec::new();
    for file in files {
        let shown = file.strip_prefix(&crates).unwrap_or(&file).to_string_lossy().replace('\\', "/");
        if NOT_THE_WINDOW.iter().any(|end| shown.ends_with(end)) { continue; }
        let Ok(text) = fs::read_to_string(&file) else { continue };
        for (n, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            // the tests of a file stand at its end: what they expect is written as numbers on purpose
            if trimmed.ends_with('{') && trimmed.contains("mod ") && trimmed.contains("test") { break; }
            if trimmed.starts_with("//") { continue; }
            let Some(why) = colour_in(trimmed) else { continue };
            if NOT_COLOURS.iter().any(|(end, piece)| shown.ends_with(end) && trimmed.contains(piece)) { continue; }
            found.push(format!("{shown}:{}: {why}: {}", n + 1, trimmed.chars().take(140).collect::<String>()));
        }
    }
    assert!(found.is_empty(), "colours written as numbers outside rustam-style — name a role instead (a new one is a new line of `role_table!`), or add the line to NOT_COLOURS if it is no colour:\n{}", found.join("\n"));
}
