use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use rustam_data::trash::{
    candidate_name, decode_path, encode_path, find_topdir, info_text, trash_in,
    volume_trash_candidates,
};

#[path = "../src/test_dir.rs"]
mod test_dir;
use test_dir::TestDir;

/// A fresh folder of the test, `<tmp>/rustam-t33-<pid>-<name>`, with `src/` and `home/Trash` in it; removed when the
/// test drops the first part, whatever way the test ends.
fn sandbox(name: &str) -> (TestDir, PathBuf, PathBuf) {
    let root = TestDir::new("t33", name);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    let home = root.join("home").join("Trash");
    (root, src, home)
}

fn read_info(p: &Path) -> (String, String) {
    let text = fs::read_to_string(p).unwrap();
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("[Trash Info]"));
    let path = lines.next().unwrap().strip_prefix("Path=").unwrap().to_string();
    let date = lines.next().unwrap().strip_prefix("DeletionDate=").unwrap().to_string();
    assert_eq!(lines.next(), None);
    (path, date)
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

#[test]
fn file_goes_to_trash() {
    let (_r, src, home) = sandbox("file");
    let f = src.join("a.txt");
    fs::write(&f, "hello").unwrap();
    let t = trash_in(&f, &home, 1000).unwrap();
    assert!(!f.exists());
    assert_eq!(t.in_trash, home.join("files").join("a.txt"));
    assert_eq!(t.info, home.join("info").join("a.txt.trashinfo"));
    assert_eq!(fs::read_to_string(&t.in_trash).unwrap(), "hello");
    let (p, _) = read_info(&t.info);
    assert_eq!(decode_path(&p), fs::canonicalize(&src).unwrap().join("a.txt"));
}

#[test]
fn directory_with_nested_files() {
    let (_r, src, home) = sandbox("dir");
    let d = src.join("proj");
    fs::create_dir_all(d.join("x/y")).unwrap();
    fs::write(d.join("x/y/deep.txt"), "deep").unwrap();
    fs::write(d.join("top.txt"), "top").unwrap();
    let t = trash_in(&d, &home, 1000).unwrap();
    assert!(!d.exists());
    assert_eq!(fs::read_to_string(t.in_trash.join("x/y/deep.txt")).unwrap(), "deep");
    assert_eq!(fs::read_to_string(t.in_trash.join("top.txt")).unwrap(), "top");
    assert!(t.info.ends_with("proj.trashinfo"));
}

#[test]
fn same_name_gets_suffix() {
    let (_r, src, home) = sandbox("dup");
    let f = src.join("same");
    fs::write(&f, "one").unwrap();
    let t1 = trash_in(&f, &home, 1000).unwrap();
    fs::write(&f, "two").unwrap();
    let t2 = trash_in(&f, &home, 1000).unwrap();
    fs::write(&f, "three").unwrap();
    let t3 = trash_in(&f, &home, 1000).unwrap();
    assert_eq!(t1.in_trash, home.join("files/same"));
    assert_eq!(t2.in_trash, home.join("files/same.2"));
    assert_eq!(t3.in_trash, home.join("files/same.3"));
    assert_eq!(t2.info, home.join("info/same.2.trashinfo"));
    assert_eq!(fs::read_to_string(&t1.in_trash).unwrap(), "one");
    assert_eq!(fs::read_to_string(&t2.in_trash).unwrap(), "two");
    let want = fs::canonicalize(&src).unwrap().join("same");
    for t in [&t1, &t2, &t3] {
        let (p, _) = read_info(&t.info);
        assert_eq!(decode_path(&p), want);
    }
}

#[test]
fn awkward_name_is_encoded_and_roundtrips() {
    let (_r, src, home) = sandbox("enc");
    let f = src.join("мой файл 100%.txt");
    fs::write(&f, "x").unwrap();
    let t = trash_in(&f, &home, 1000).unwrap();
    let (p, _) = read_info(&t.info);
    assert!(p.ends_with("/%D0%BC%D0%BE%D0%B9%20%D1%84%D0%B0%D0%B9%D0%BB%20100%25.txt"), "{p}");
    assert!(p.is_ascii());
    assert_eq!(decode_path(&p), fs::canonicalize(&src).unwrap().join("мой файл 100%.txt"));
    assert!(t.in_trash.ends_with("мой файл 100%.txt"));
}

#[test]
fn symlink_moves_itself_not_target() {
    let (_r, src, home) = sandbox("link");
    let target = src.join("target.txt");
    fs::write(&target, "t").unwrap();
    let link = src.join("lnk");
    symlink(&target, &link).unwrap();
    let t = trash_in(&link, &home, 1000).unwrap();
    assert!(fs::symlink_metadata(&link).is_err());
    assert!(fs::symlink_metadata(&t.in_trash).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_link(&t.in_trash).unwrap(), target);
    assert_eq!(fs::read_to_string(&target).unwrap(), "t");
}

#[test]
fn missing_path_is_error_and_trash_untouched() {
    let (_r, src, home) = sandbox("missing");
    let err = trash_in(&src.join("nope"), &home, 1000).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert!(!home.exists());
}

#[test]
fn date_is_local_time_in_spec_form() {
    let (_r, src, home) = sandbox("date");
    let f = src.join("d");
    fs::write(&f, "").unwrap();
    let before = chrono::Local::now().naive_local();
    let t = trash_in(&f, &home, 1000).unwrap();
    let after = chrono::Local::now().naive_local();
    let (_, date) = read_info(&t.info);
    assert_eq!(date.len(), 19);
    assert_eq!(date.as_bytes()[10], b'T');
    let parsed = NaiveDateTime::parse_from_str(&date, "%Y-%m-%dT%H:%M:%S").unwrap();
    assert!(parsed >= before - chrono::Duration::seconds(1));
    assert!(parsed <= after + chrono::Duration::seconds(1));
}

#[test]
fn created_dirs_are_0700() {
    let (_r, src, home) = sandbox("perm");
    let f = src.join("p");
    fs::write(&f, "").unwrap();
    trash_in(&f, &home, 1000).unwrap();
    assert_eq!(mode(&home.join("files")), 0o700);
    assert_eq!(mode(&home.join("info")), 0o700);
}

#[test]
fn encode_decode_pure() {
    assert_eq!(encode_path(Path::new("/a/b-c_d.e~f")), "/a/b-c_d.e~f");
    assert_eq!(encode_path(Path::new("/a b/ё")), "/a%20b/%D1%91");
    assert_eq!(decode_path("/a%20b/%D1%91"), PathBuf::from("/a b/ё"));
    assert_eq!(decode_path("100%"), PathBuf::from("100%"));
    assert_eq!(decode_path("%zz1"), PathBuf::from("%zz1"));
}

#[test]
fn candidate_names_and_info_text() {
    let base = OsString::from("report.txt");
    assert_eq!(candidate_name(&base, 1), OsString::from("report.txt"));
    assert_eq!(candidate_name(&base, 2), OsString::from("report.txt.2"));
    assert_eq!(candidate_name(&base, 10), OsString::from("report.txt.10"));
    let d = NaiveDateTime::parse_from_str("2026-11-18T09:05:03", "%Y-%m-%dT%H:%M:%S").unwrap();
    assert_eq!(
        info_text("/a/b", &d),
        "[Trash Info]\nPath=/a/b\nDeletionDate=2026-11-18T09:05:03\n"
    );
}

#[test]
fn topdir_is_topmost_dir_with_same_device() {
    let dev = |p: &Path| -> io::Result<u64> {
        Ok(if p.starts_with("/mnt/usb") { 2 } else { 1 })
    };
    let top = find_topdir(Path::new("/mnt/usb/docs/deep/f.txt"), &dev).unwrap();
    assert_eq!(top, PathBuf::from("/mnt/usb"));
    let top = find_topdir(Path::new("/home/u/f.txt"), &dev).unwrap();
    assert_eq!(top, PathBuf::from("/"));
    let top = find_topdir(Path::new("/mnt/usb/f.txt"), &dev).unwrap();
    assert_eq!(top, PathBuf::from("/mnt/usb"));
}

#[test]
fn volume_trash_choice() {
    let top = Path::new("/mnt/usb");
    // .Trash with the sticky bit (and not a link) -> .Trash/$uid, with the fallback .Trash-$uid after it.
    let ok = volume_trash_candidates(top, 1000, &|_| true);
    assert_eq!(ok[0], PathBuf::from("/mnt/usb/.Trash/1000"));
    assert_eq!(ok[1], PathBuf::from("/mnt/usb/.Trash-1000"));
    // Without sticky, or a link -> only .Trash-$uid.
    let bad = volume_trash_candidates(top, 1000, &|_| false);
    assert_eq!(bad, vec![PathBuf::from("/mnt/usb/.Trash-1000")]);
}

#[test]
fn sticky_real_dir_check_on_disk() {
    let (root, _src, _home) = sandbox("sticky");
    let sticky = root.join("vol-sticky/.Trash");
    let plain = root.join("vol-plain/.Trash");
    let linked = root.join("vol-link/.Trash");
    fs::create_dir_all(&sticky).unwrap();
    fs::create_dir_all(&plain).unwrap();
    fs::create_dir_all(root.join("vol-link/real")).unwrap();
    fs::set_permissions(&sticky, fs::Permissions::from_mode(0o1777)).unwrap();
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o777)).unwrap();
    fs::set_permissions(root.join("vol-link/real"), fs::Permissions::from_mode(0o1777)).unwrap();
    symlink(root.join("vol-link/real"), &linked).unwrap();

    let pick = |top: &Path| {
        volume_trash_candidates(top, 1000, &rustam_data::trash::is_sticky_real_dir)[0].clone()
    };
    assert_eq!(pick(&root.join("vol-sticky")), sticky.join("1000"));
    assert_eq!(pick(&root.join("vol-plain")), root.join("vol-plain/.Trash-1000"));
    assert_eq!(pick(&root.join("vol-link")), root.join("vol-link/.Trash-1000"));
    assert_eq!(pick(&root.join("vol-missing")), root.join("vol-missing/.Trash-1000"));
    // The file and the trash in the sandbox share one device (a check that the tests do not reach another volume).
    assert_eq!(fs::metadata(&sticky).unwrap().dev(), fs::metadata(&plain).unwrap().dev());
}

/// A name that fits a file name by itself but not with `.trashinfo` after it: the entry still gets a name, the info
/// file holds the whole original path, and a second one of the same name (and one that differs only past the cut) is
/// a different entry.
#[test]
fn a_name_too_long_for_its_info_file_is_cut_and_stays_unique() {
    let (_r, src, home) = sandbox("long");
    for text in ["a".repeat(250), "ё".repeat(125)] {
        let f = src.join(&text);
        fs::write(&f, "one").unwrap();
        let t1 = trash_in(&f, &home, 1000).expect("a 250-byte name");
        fs::write(&f, "two").unwrap();
        let t2 = trash_in(&f, &home, 1000).expect("the same name again");
        assert_ne!(t1.in_trash, t2.in_trash);
        for (t, content) in [(&t1, "one"), (&t2, "two")] {
            let name = t.in_trash.file_name().unwrap();
            assert!(name.len() + ".trashinfo".len() <= 255 && t.info.file_name().unwrap().len() <= 255);
            assert!(name.to_str().is_some_and(|n| text.starts_with(n.split(".2").next().unwrap())), "the name stays text and a prefix of the original");
            assert_eq!(fs::read_to_string(&t.in_trash).unwrap(), content);
            assert_eq!(decode_path(&read_info(&t.info).0), fs::canonicalize(&src).unwrap().join(&text));
        }
        assert!(!f.exists());
    }
    // two names equal up to the cut are two entries, each with its own info
    let (one, other) = (format!("{}x", "b".repeat(250)), format!("{}y", "b".repeat(250)));
    for name in [&one, &other] { fs::write(src.join(name), name).unwrap(); }
    let (t1, t2) = (trash_in(&src.join(&one), &home, 1000).unwrap(), trash_in(&src.join(&other), &home, 1000).unwrap());
    assert_ne!(t1.in_trash, t2.in_trash);
    assert_eq!(fs::read_to_string(&t1.in_trash).unwrap(), one);
    assert_eq!(fs::read_to_string(&t2.in_trash).unwrap(), other);
    assert!(decode_path(&read_info(&t2.info).0).ends_with(&other));
    // a name that fits is the entry's name as before
    assert_eq!(rustam_data::trash::fit_base(OsString::from("a".repeat(234))), OsString::from("a".repeat(234)));
}
