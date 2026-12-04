use super::*;
use std::collections::HashSet;
use std::process::Command;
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

/// The three roots of the built-in look, written out.
const DEFAULT_ROOTS: &str = "[base]\nbackground = \"#000000\"\ntext = \"#D8D8D8\"\naccent = \"#1BA7E9\"\n";
/// A light style of three lines.
const LIGHT: &str = "[base]\nbackground = \"#FFFFFF\"\ntext = \"#222222\"\naccent = \"#D6336C\"\n";
/// A dark style of three lines that is not the built-in one.
const DARK: &str = "[base]\nbackground = \"#101418\"\ntext = \"#E6E6E6\"\naccent = \"#7FD962\"\n";

fn style_of(text: &str) -> Style {
    let (style, problems) = Style::from_text("x", text);
    assert!(problems.is_empty(), "{problems:?}");
    style
}

fn assert_all_defaults(style: &Style, what: &str) {
    for base in Base::ALL { assert_eq!(style.base(base), base.default(), "{what}: {base:?}"); }
    for role in Role::ALL { assert_eq!(style.color(role), role.default(), "{what}: {role:?}"); }
}

#[test]
fn built_in_matches_every_table_default() {
    let style = Style::builtin();
    assert_all_defaults(&style, "built-in");
    assert_eq!(style.id(), "default");
    assert_eq!(style.name(), "Default");
    assert!(style.dir().is_none());
    assert_eq!(style.roundness(), 1.0);
}

#[test]
fn empty_file_starter_and_default_roots_give_every_base_colour_and_role_at_its_default() {
    for (what, text) in [("empty", String::new()), ("starter", starter("X")), ("default roots", DEFAULT_ROOTS.to_owned())] {
        assert_all_defaults(&style_of(&text), what);
    }
    // the contrast rule gives black over the built-in accent
    assert_eq!(Style::builtin().base(Base::OnAccent), opaque(0x000000));
    assert_eq!(derived(Base::OnAccent.default(), Base::OnAccent.relation(), &Base::ALL.map(Base::default)), opaque(0x000000));
}

#[test]
fn base_relations_name_only_roots_and_the_terminal_ground() {
    for base in Base::ALL {
        let named: Vec<Base> = match base.relation() {
            Relation::Root | Relation::Fixed => vec![],
            Relation::Is(a) | Relation::Contrast(a) => vec![a],
            Relation::Mix(a, b) => vec![a, b],
            Relation::Polar(ground, _) => { assert!(ground == Base::TerminalBackground || ground.relation() == Relation::Root, "{base:?}"); vec![] }
        };
        for other in named { assert_eq!(other.relation(), Relation::Root, "{base:?} names {other:?}"); }
    }
    let roots: Vec<Base> = Base::ALL.into_iter().filter(|b| b.relation() == Relation::Root).collect();
    assert_eq!(roots, [Base::Background, Base::Text, Base::Accent]);
    let ground = Base::ALL.iter().position(|b| *b == Base::TerminalBackground).unwrap();
    assert!(ground < Base::ALL.iter().position(|b| *b == Base::TerminalText).unwrap());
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
        if matches!(role.relation(), Relation::Is(_) | Relation::Mix(..)) {
            let color = style.color(role);
            // `Is(Muted)` keeps the built-in distance from the anchor, so green is a little darker there
            assert!(color.g >= 180 && color.r <= 60, "{role:?}: {color:?}");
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
fn terminal_background_alone_turns_the_terminal_to_its_light_set_while_the_window_stays_dark() {
    let style = style_of("[terminal]\nbackground = \"#FFFFFF\"\n");
    assert_eq!(style.base(Base::TerminalBackground), opaque(0xFFFFFF));
    assert_eq!(style.color(Role::TermBackground), opaque(0xFFFFFF));
    assert_eq!(style.color(Role::TermBarTrough), opaque(0xFFFFFF));
    assert_eq!(style.color(Role::TermCursor), opaque(0x0C0C0C));
    assert_eq!(style.color(Role::TermCursorText), opaque(0xF3F3F3));
    assert_eq!(style.color(Role::TermSelection), opaque(0x0C0C0C));
    assert_eq!(style.color(Role::TermHighlight), hex(0x0C0C0C30));
    assert_eq!(style.color(Role::Ansi1), opaque(0xCF222E));
    assert_eq!(style.color(Role::Ansi15), opaque(0x8C959F));
    assert_eq!(style.base(Base::TerminalText), opaque(0x1B5E9E));
    // the window is untouched
    for role in Role::ALL.into_iter().filter(|r| r.section() == "colors") {
        assert_eq!(style.color(role), role.default(), "{role:?}");
    }
    // a terminal colour the file gives wins over the set
    let style = style_of("[terminal]\nbackground = \"#FFFFFF\"\ncursor = \"#123456\"\nansi_1 = \"#654321\"\ntext = \"#AABBCC\"\n");
    assert_eq!(style.color(Role::TermCursor), opaque(0x123456));
    assert_eq!(style.color(Role::Ansi1), opaque(0x654321));
    assert_eq!(style.color(Role::TermText), opaque(0xAABBCC));
    assert_eq!(style.color(Role::Ansi2), opaque(0x116329));
}

#[test]
fn a_dark_custom_file_keeps_the_dark_terminal_set() {
    let style = style_of(DARK);
    assert_eq!(style.color(Role::TermCursor), Role::TermCursor.default());
    assert_eq!(style.color(Role::Ansi1), Role::Ansi1.default());
    assert_eq!(style.base(Base::Danger), Base::Danger.default());
    assert_eq!(style.base(Base::OnAccent), opaque(0x000000));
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

// ---- readability of a light and a dark ground ----

fn ratio(style: &Style, text: Role, ground: Role) -> f64 { contrast_ratio(style.color(text), style.color(ground)) }

/// (text, ground, the least contrast ratio) of the pairs a user sees together.
fn pairs() -> Vec<(Role, Role, f64)> {
    let mut list = Vec::new();
    for ground in [Role::Ground, Role::Panel, Role::Popup, Role::Field, Role::Tip] { list.push((Role::Text, ground, 4.5)); }
    for ground in [Role::Hover, Role::RowHover, Role::Selected, Role::SessionSelected, Role::Button] { list.push((Role::Text, ground, 3.0)); }
    list.push((Role::TextMuted, Role::Panel, 3.0));
    list.push((Role::TextOnAccent, Role::Accent, 3.0));
    for ground in [Role::NoticeStrip, Role::PermitStrip, Role::AskSendAll, Role::AskDismissAll] { list.push((Role::TextOnStrong, ground, 3.0)); }
    list.push((Role::IconLetter, Role::IconPlate, 3.0));
    list.push((Role::Danger, Role::Panel, 3.0));
    list.push((Role::Warn, Role::Panel, 3.0));
    list.push((Role::StatusWorking, Role::SessionGround, 3.0));
    list.push((Role::StatusDone, Role::SessionGround, 3.0));
    list.push((Role::MemoryText, Role::MemoryStrip, 3.0));
    list.push((Role::TermText, Role::TermBackground, 3.0));
    list.push((Role::TermCursor, Role::TermBackground, 3.0));
    for i in 0..16 { list.push((Role::ansi(i), Role::TermBackground, 3.0)); }
    list.push((Role::TermSelectionText, Role::TermSelection, 3.0));
    list
}

/// Pairs that cannot reach their number with the relations of the light set, with the ratio each does reach on the light
/// file `LIGHT` (reported to the owner; the test keeps them from getting worse).
const LIGHT_SHORT: &[(Role, Role, f64)] = &[];

fn shortfalls(style: &Style, known: &[(Role, Role, f64)]) -> Vec<String> {
    let mut out = Vec::new();
    for (text, ground, least) in pairs() {
        let least = known.iter().find(|(t, g, _)| *t == text && *g == ground).map_or(least, |(.., floor)| *floor);
        let got = ratio(style, text, ground);
        if got + 0.005 < least { out.push(format!("{text:?} on {ground:?}: {got:.2} < {least:.2}")); }
    }
    out
}

fn max_channel_difference(a: Color, b: Color) -> u8 {
    (0..3).map(|i| a.rgb()[i].abs_diff(b.rgb()[i])).max().unwrap()
}

#[test]
fn a_light_file_of_three_lines_reads_everywhere() {
    let style = style_of(LIGHT);
    let short = shortfalls(&style, LIGHT_SHORT);
    assert!(short.is_empty(), "{}", short.join("\n"));
    for other in [Role::Panel, Role::WorkGround] {
        assert!(max_channel_difference(style.color(Role::RowHover), style.color(other)) >= 8, "RowHover vs {other:?}");
    }
    assert!(is_light(style.color(Role::Ground)) && is_light(style.color(Role::Popup)));
}

/// Pairs the built-in dark look has and the dark custom file `DARK` (a slightly lighter ground than black) loses a little
/// of: the fixed dark terminal set is kept, so these two reach 2.6 there (reported to the owner).
const DARK_SHORT: &[(Role, Role, f64)] = &[(Role::Ansi1, Role::TermBackground, 2.6), (Role::Ansi13, Role::TermBackground, 2.6)];

#[test]
fn a_dark_custom_file_reads_everywhere_the_built_in_look_does() {
    let built_in = Style::builtin();
    let dark = style_of(DARK);
    // a pair the built-in look itself does not reach (black on black) is not asked of the dark file either
    let mut asked = Vec::new();
    for (text, ground, least) in pairs() {
        if ratio(&built_in, text, ground) + 0.005 >= least { asked.push((text, ground, least)); }
    }
    assert!(asked.len() > 30, "{}", asked.len());
    for (text, ground, least) in asked {
        let least = DARK_SHORT.iter().find(|(t, g, _)| *t == text && *g == ground).map_or(least, |(.., floor)| *floor);
        let got = ratio(&dark, text, ground);
        assert!(got + 0.005 >= least, "{text:?} on {ground:?}: {got:.2} < {least:.2}");
    }
}

#[test]
fn contrasts() {
    let built_in = Style::builtin();
    let light = style_of(LIGHT);
    println!("{:<44}{:>9}{:>9}", "pair", "built-in", "light");
    for (text, ground, least) in pairs() {
        println!("{:<44}{:>9.2}{:>9.2}  (>= {least})", format!("{text:?} on {ground:?}"), ratio(&built_in, text, ground), ratio(&light, text, ground));
    }
    let short = shortfalls(&light, LIGHT_SHORT);
    assert!(short.is_empty(), "{}", short.join("\n"));
}

#[test]
fn a_base_colour_removed_from_a_light_file_is_worked_out_from_its_roots() {
    // the file gives everything but `raised`: the popup is a light colour under dark text, not the dark default
    let style = style_of(&format!("{LIGHT}surface = \"#F4F4F4\"\nmuted = \"#6B6B6B\"\nedge = \"#C8C8C8\"\n"));
    assert!(is_light(style.base(Base::Raised)), "{:?}", style.base(Base::Raised));
    assert!(ratio(&style, Role::Text, Role::Popup) >= 4.5);
    assert_ne!(style.base(Base::Raised), Base::Raised.default());
    // a base colour the file gives is kept as it is
    assert_eq!(style.base(Base::Surface), opaque(0xF4F4F4));
    // the signal colours follow the ground too
    let style = style_of(LIGHT);
    assert_eq!(style.base(Base::Danger), opaque(0xC92A2A));
    assert_eq!(style.base(Base::Ok), opaque(0x2B8A3E));
    assert_eq!(style.base(Base::OnAccent), opaque(0xFFFFFF));
}

// ---- pictures ----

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
fn a_fifo_and_a_directory_under_a_picture_name_are_problems_not_hangs() {
    let folder = TestFolder::new();
    fs::write(folder.0.join("style.toml"), "name = \"Odd\"\n").unwrap();
    fs::create_dir_all(folder.0.join("pictures/folder.svg")).unwrap();
    let (style, problems) = Style::load(&folder.0);
    assert_eq!(problems.iter().map(ToString::to_string).collect::<Vec<_>>(), ["pictures/folder.svg: not a regular file"]);
    assert!(style.picture(Picture::Folder).is_none());
    let fifo = folder.0.join("pictures/pin.png");
    match Command::new("mkfifo").arg(&fifo).status() {
        Ok(status) if status.success() => {
            let (style, problems) = Style::load(&folder.0);
            let messages: Vec<String> = problems.iter().map(ToString::to_string).collect();
            assert!(messages.contains(&"pictures/pin.png: not a regular file".to_owned()), "{messages:?}");
            assert!(style.picture(Picture::Pin).is_none());
        }
        other => println!("skipped the FIFO half: mkfifo is not available ({other:?})"),
    }
    // a link to a regular file is fine
    fs::write(folder.0.join("real.svg"), b"<svg/>").unwrap();
    if std::os::unix::fs::symlink(folder.0.join("real.svg"), folder.0.join("pictures/link.svg")).is_ok() {
        let (style, _) = Style::load(&folder.0);
        assert_eq!(&*style.picture(Picture::Link).unwrap(), b"<svg/>");
    }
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
            Relation::Fixed | Relation::Root | Relation::Polar(..) | Relation::Contrast(_) => continue,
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

// ---- the guard: no colour of the window is written as numbers outside this crate ----

fn number(token: &str) -> Option<u32> {
    let token = token.trim().trim_end_matches("u8");
    let value = match token.strip_prefix("0x") { Some(hex) => u32::from_str_radix(hex, 16).ok()?, None => token.parse().ok()? };
    (value <= 255).then_some(value)
}

fn numbers(list: &str) -> Option<Vec<u32>> { list.split(',').map(number).collect() }

/// Why the text (one line, or a literal joined from several) holds a colour written as numbers, or `None`.
fn colour_in(line: &str) -> Option<&'static str> {
    let mut rest = line;
    while let Some(at) = rest.find("Color {") {
        let body = rest[at + 7..].split('}').next().unwrap_or("");
        let fields: Vec<&str> = body.split(',').map(str::trim).filter(|f| !f.is_empty()).collect();
        let values: Option<Vec<u32>> = fields.iter().zip(["r:", "g:", "b:", "a:"]).map(|(field, name)| number(field.strip_prefix(name)?)).collect();
        if fields.len() == 4 && values.as_ref().is_some_and(|v| v.len() == 4 && v.iter().any(|&n| n != 0)) { return Some("a Color of numbers"); }
        if fields.first().and_then(|f| f.strip_prefix("r:")).and_then(number).is_some() && values.is_none() { return Some("a Color with a numeric channel"); }
        rest = &rest[at + 7..];
    }
    for name in ["from_rgba8(", "from_rgba("] {
        let mut rest = line;
        while let Some(at) = rest.find(name) {
            if rest[at + name.len()..].trim_start().starts_with(|c: char| c.is_ascii_digit()) { return Some("from_rgba of numbers"); }
            rest = &rest[at + name.len()..];
        }
    }
    if line.contains("rustam_style::hex(") { return Some("the crate's hex(…) of a number"); }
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

/// The braces of a line that count: those inside a string, a char or a comment do not.
fn braces(line: &str, lexer: &mut Lexer) -> (i32, i32) {
    let chars: Vec<char> = line.chars().collect();
    let (mut opens, mut closes, mut i) = (0, 0, 0);
    let is_ident = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_');
    while i < chars.len() {
        let c = chars[i];
        if let Some(hashes) = lexer.raw {
            if c == '"' && chars.get(i + 1..i + 1 + hashes).is_some_and(|tail| tail.iter().all(|&h| h == '#')) {
                lexer.raw = None;
                i += hashes;
            }
        } else if lexer.string {
            if c == '\\' { i += 1; } else if c == '"' { lexer.string = false; }
        } else if lexer.block {
            if c == '*' && chars.get(i + 1) == Some(&'/') { lexer.block = false; i += 1; }
        } else if c == '"' {
            lexer.string = true;
        } else if c == 'r' && (i == 0 || !is_ident(chars.get(i - 1)) || (chars[i - 1] == 'b' && (i < 2 || !is_ident(chars.get(i - 2)))))
            && chars[i + 1..].iter().find(|&&h| h != '#') == Some(&'"') {
            // a raw string: r"…", r#"…"#, br#"…"#
            let hashes = chars[i + 1..].iter().take_while(|&&h| h == '#').count();
            lexer.raw = Some(hashes);
            i += 1 + hashes;
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            break;
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            lexer.block = true;
            i += 1;
        } else if c == '\'' {
            // a char literal ('x' or '\x'); a lifetime has no closing quote right after one char
            if chars.get(i + 1) == Some(&'\\') {
                if let Some(end) = chars.get(i + 3..).and_then(|tail| tail.iter().position(|&ch| ch == '\'')) { i += 3 + end; }
            } else if chars.get(i + 2) == Some(&'\'') { i += 2; }
        } else if c == '{' {
            opens += 1;
        } else if c == '}' {
            closes += 1;
        }
        i += 1;
    }
    (opens, closes)
}

/// What a line leaves open for the next one while the braces of a module are counted.
#[derive(Default)]
struct Lexer { raw: Option<usize>, string: bool, block: bool }

/// The colours written as numbers in a source text: (line number, reason, the line). The body of a test module is
/// skipped by its braces and the scan goes on after it; a `Color {` literal that goes on over several lines is joined.
fn scan(text: &str) -> Vec<(usize, &'static str, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.starts_with("//") { i += 1; continue; }
        if trimmed.ends_with('{') && trimmed.contains("mod ") && trimmed.contains("test") {
            let mut depth = 0;
            let mut lexer = Lexer::default();
            while i < lines.len() {
                let (opens, closes) = braces(lines[i], &mut lexer);
                depth += opens - closes;
                i += 1;
                if depth <= 0 { break; }
            }
            continue;
        }
        let mut joined = trimmed.to_owned();
        if let Some(at) = trimmed.rfind("Color {") {
            let mut last = i;
            while !joined[at..].contains('}') && last + 1 < lines.len() && last - i < 12 {
                last += 1;
                joined.push(' ');
                joined.push_str(lines[last].trim());
            }
        }
        if let Some(why) = colour_in(&joined) { found.push((i + 1, why, trimmed.to_owned())); }
        i += 1;
    }
    found
}

/// A file that is a test file, not just a name with `test` in it.
fn is_test_file(name: &str) -> bool {
    name == "tests.rs" || name == "testing.rs" || name.ends_with("_tests.rs") || name.starts_with("tests_")
}

#[test]
fn the_guard_catches_every_form_of_a_colour_in_numbers() {
    let caught = |text: &str| scan(text).iter().map(|(n, why, _)| (*n, *why)).collect::<Vec<_>>();
    assert_eq!(caught("let c = Color { r: 1, g: 2, b: 3, a: 255 };"), [(1, "a Color of numbers")]);
    assert_eq!(caught("let c = Color::from_rgba8(10, 20, 30, 255);"), [(1, "from_rgba of numbers")]);
    assert_eq!(caught("let c = ColorU8::from_rgba(1, 2, 3, 4);"), [(1, "from_rgba of numbers")]);
    assert_eq!(caught("let c = rustam_style::hex(0x112233FF);"), [(1, "the crate's hex(…) of a number")]);
    assert_eq!(caught("let c = rgba(1, 2, 3, 4);"), [(1, "rgb(…) of numbers")]);
    assert_eq!(caught("let c = [10, 20, 30];"), [(1, "an array of three or four numbers")]);
    // a literal spread over several lines is joined
    assert_eq!(caught("let c = Color {\n    r: 10,\n    g: 20,\n    b: 30,\n    a: 255,\n};"), [(1, "a Color of numbers")]);
    assert_eq!(caught("fn f() {}\nlet c = Color { r: 10,\n g: 20,\n b: 30,\n a: 255 };"), [(2, "a Color of numbers")]);
    // what comes after the first test module is scanned, what is inside it is not
    let text = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {\n        let c = [1, 2, 3];\n        let s = \"}\";\n        let k = '}';\n        let raw = r#\"{ { {\n {\"#;\n    }\n}\nlet bad = [9, 9, 9];\n#[cfg(test)]\nmod more_tests {\n    let ok = [4, 5, 6];\n}\nlet worse = rgba(7, 8, 9, 1);\n";
    assert_eq!(caught(text), [(12, "an array of three or four numbers"), (17, "rgb(…) of numbers")]);
}

#[test]
fn the_guard_leaves_alone_what_is_no_colour() {
    let caught = |text: &str| scan(text).len();
    assert_eq!(caught("let c = Color { r, g, b, a };"), 0);
    assert_eq!(caught("let c = Color::from_rgba8(r, g, b, 255);"), 0);
    assert_eq!(caught("let c = Color::from_rgba(red, 0.5, 0.5, 1.0);"), 0);
    assert_eq!(caught("let c = Color { r: 0, g: 0, b: 0, a: 0 };"), 0);
    assert_eq!(caught("// let c = Color { r: 1, g: 2, b: 3, a: 255 };"), 0);
    assert_eq!(caught("let c = Role::Accent.color();"), 0);
    assert_eq!(caught("let c = Color {\n    r: x,\n    g: y,\n    b: z,\n    a: w,\n};"), 0);
    assert_eq!(caught("let v = [1, 2];\nlet w = [0, 0, 0];"), 0);
    assert!(is_test_file("tests.rs") && is_test_file("session_tests.rs") && is_test_file("tests_pager.rs") && is_test_file("testing.rs"));
    assert!(!is_test_file("latest.rs") && !is_test_file("contest_view.rs") && !is_test_file("attestation.rs") && !is_test_file("build.rs"));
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
    const NOT_THE_WINDOW: &[&str] = &[
        "rustam/src/demo.rs",                    // the developer's animation demo
        "rustam-glyphs/examples/bench.rs",       // developer programs that draw a test sheet or time the glyph drawing;
        "rustam-glyphs/examples/glyph-sheet.rs", // the cells they draw are never shown in the window
        "rustam-tray/examples/sheet.rs",
    ];
    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() { if name != "tests" && name != "target" { sources(&path, out); } }
            else if name.ends_with(".rs") && !is_test_file(&name) { out.push(path); }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the crates folder").to_path_buf();
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).expect("the crates folder").flatten() {
        if entry.file_name() == "rustam-style" { continue; }
        sources(&entry.path().join("src"), &mut files);
        sources(&entry.path().join("examples"), &mut files);
        let build = entry.path().join("build.rs");
        if build.is_file() { files.push(build); }
    }
    files.sort();
    assert!(files.len() > 100, "the scan found the workspace's sources ({} files)", files.len());
    let mut found = Vec::new();
    for file in files {
        let shown = file.strip_prefix(&crates).unwrap_or(&file).to_string_lossy().replace('\\', "/");
        if NOT_THE_WINDOW.iter().any(|end| shown.ends_with(end)) { continue; }
        let Ok(text) = fs::read_to_string(&file) else { continue };
        for (n, why, line) in scan(&text) {
            if NOT_COLOURS.iter().any(|(end, piece)| shown.ends_with(end) && line.contains(piece)) { continue; }
            found.push(format!("{shown}:{n}: {why}: {}", line.chars().take(140).collect::<String>()));
        }
    }
    assert!(found.is_empty(), "colours written as numbers outside rustam-style — name a role instead (a new one is a new line of `role_table!`), or add the line to NOT_COLOURS if it is no colour:\n{}", found.join("\n"));
}
