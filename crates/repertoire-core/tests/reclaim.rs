//! When folders last changed (`Dir::newest`), and the regenerable folders
//! (`Tree::reclaimable`) listed from it.

mod common;

use common::*;
use repertoire_core::snapshot::{self, Meta};
use repertoire_core::{ByPath, Ctx, Event, Id, Tree, Viewer, Visibility, Why};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY: u64 = 86_400;

fn at(days: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(4_000_000_000 + days * DAY)
}

fn secs(days: u64) -> i64 {
    (4_000_000_000 + days * DAY) as i64
}

/// Set the mtime of a file or a folder.
fn touch(p: &Path, days: u64) {
    fs::File::open(p).unwrap().set_modified(at(days)).unwrap();
}

fn file(p: &Path, len: usize, days: u64) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, vec![1u8; len]).unwrap();
    touch(p, days);
}

fn newest(t: &Tree, p: &Path) -> i64 {
    t.dir(t.lookup(p).unwrap()).unwrap().newest
}

/// Folders' own mtimes, deepest first so a parent isn't bumped after.
fn age_dirs(root: &Path, days: u64) {
    let mut dirs = vec![root.to_path_buf()];
    let mut i = 0;
    while i < dirs.len() {
        for e in fs::read_dir(&dirs[i]).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                dirs.push(e.path());
            }
        }
        i += 1;
    }
    for d in dirs.iter().rev() {
        touch(d, days);
    }
}

#[test]
fn newest_is_the_latest_change_below() {
    let root = scratch("newest");
    file(&root.join("a/b/old"), 10, 1);
    file(&root.join("a/b/c/newer"), 10, 30);
    file(&root.join("a/x"), 10, 5);
    file(&root.join("d/only"), 10, 2);
    age_dirs(&root, 0);

    let mut t = fresh(&root);
    t.check().unwrap();
    assert_eq!(newest(&t, &root.join("a/b/c")), secs(30));
    assert_eq!(newest(&t, &root.join("a/b")), secs(30));
    assert_eq!(newest(&t, &root.join("a")), secs(30));
    assert_eq!(newest(&t, &root.join("d")), secs(2));
    assert_eq!(newest(&t, &root), secs(30));

    // Snapshots don't store it: a load works it out again.
    let meta = Meta { fs_id: "/dev/test".into(), saved_at: 0, mounts: vec![root.clone()] };
    let (back, _) = snapshot::decode(&snapshot::encode(&t, &meta)).unwrap();
    for p in ["a/b/c", "a/b", "a", "d", ""] {
        assert_eq!(newest(&back, &root.join(p)), newest(&t, &root.join(p)), "{p}");
    }

    // An event raises the folders above it, and only those.
    let s = scanner();
    let cx = Ctx { scanner: &s, access: &ByPath, handle_path: &|_| None };
    file(&root.join("d/only"), 20, 40);
    touch(&root.join("d"), 0);
    let d = t.lookup(&root.join("d")).unwrap();
    t.apply(&Event::Modified { dir: d, name: b"only".to_vec().into() }, &cx);
    assert_eq!(newest(&t, &root.join("d")), secs(40));
    assert_eq!(newest(&t, &root), secs(40));
    assert_eq!(newest(&t, &root.join("a")), secs(30), "a sibling isn't touched");

    // A new file, and a folder made elsewhere and moved in.
    file(&root.join("a/b/fresh"), 10, 50);
    let b = t.lookup(&root.join("a/b")).unwrap();
    t.apply(&Event::Created { dir: b, name: b"fresh".to_vec().into() }, &cx);
    assert_eq!(newest(&t, &root.join("a")), secs(50));
    file(&root.join("moved/inside"), 10, 60);
    touch(&root.join("moved"), 0);
    t.apply(&Event::Created { dir: t.lookup(&root).unwrap(), name: b"moved".to_vec().into() }, &cx);
    let moved: Id = t.lookup(&root.join("moved")).unwrap();
    fs::rename(root.join("moved"), root.join("d/moved")).unwrap();
    t.move_to(moved, d, b"moved");
    assert_eq!(newest(&t, &root.join("d")), secs(60));
    t.check().unwrap();
    remove_all(&root).unwrap();
}

fn listed(t: &Tree, v: &Viewer, owner: Option<u32>) -> Vec<(String, Why)> {
    let above = |_| true;
    let mut vis = Visibility::new(t, v, &above);
    let root = t.mounts()[0];
    let base = t.path(root);
    let mut out: Vec<_> = t
        .reclaimable(None, owner, &mut vis)
        .into_iter()
        .map(|(id, why)| (t.path(id).strip_prefix(&base).unwrap().display().to_string(), why))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn reclaimable_folders_are_the_outermost_matches() {
    let root = scratch("reclaim");
    // A Cargo target with tagged subtargets (cross builds), which mustn't
    // be listed again.
    file(&root.join("game/Cargo.toml"), 10, 1);
    file(&root.join("game/target/CACHEDIR.TAG"), 10, 1);
    file(&root.join("game/target/debug/big"), 300_000, 10);
    file(&root.join("game/target/docker/x86/CACHEDIR.TAG"), 10, 1);
    file(&root.join("game/target/docker/x86/blob"), 100_000, 3);
    // A custom CARGO_TARGET_DIR, named anything.
    file(&root.join(".cache/agent-target/CACHEDIR.TAG"), 10, 2);
    file(&root.join(".cache/agent-target/debug/x"), 50_000, 2);
    // node_modules counts only beside a package.json.
    file(&root.join("web/package.json"), 10, 4);
    file(&root.join("web/node_modules/left-pad/index.js"), 10, 4);
    file(&root.join("web/node_modules/left-pad/node_modules/x/i.js"), 10, 4);
    file(&root.join("notes/node_modules/keep"), 10, 4);
    // A virtualenv.
    file(&root.join("tool/.venv/pyvenv.cfg"), 10, 6);
    file(&root.join("tool/.venv/lib/site.py"), 10, 6);
    // A folder named target without the tag stays.
    file(&root.join("photos/target/img.jpg"), 10, 1);
    age_dirs(&root, 0);

    let t = fresh(&root);
    let me = Viewer::root();
    let found = listed(&t, &me, None);
    assert_eq!(
        found,
        vec![
            (".cache/agent-target".to_string(), Why::CacheTag),
            ("game/target".to_string(), Why::CacheTag),
            ("tool/.venv".to_string(), Why::Venv),
            ("web/node_modules".to_string(), Why::NodeModules),
        ]
    );
    // Their age is the latest change inside, not the folder's own date.
    assert_eq!(newest(&t, &root.join("game/target")), secs(10));
    assert_eq!(newest(&t, &root.join("web/node_modules")), secs(4));

    // Only what the owner can delete: someone else's matches are skipped.
    let owner = t.dir(t.mounts()[0]).unwrap().uid;
    assert_eq!(listed(&t, &me, Some(owner)).len(), 4);
    assert!(listed(&t, &me, Some(owner.wrapping_add(4242))).is_empty());
    // Below one folder only.
    let above = |_| true;
    let mut vis = Visibility::new(&t, &me, &above);
    let game = t.lookup(&root.join("game")).unwrap();
    let under: Vec<_> = t.reclaimable(Some(game), None, &mut vis).into_iter().map(|(id, _)| t.path(id)).collect();
    assert_eq!(under, vec![root.join("game/target")]);
    remove_all(&root).unwrap();
}

#[test]
fn strangers_get_nothing_they_could_not_list() {
    use std::os::unix::fs::PermissionsExt;
    let root = scratch("reclaim-perm");
    file(&root.join("private/proj/target/CACHEDIR.TAG"), 10, 1);
    file(&root.join("private/proj/target/x"), 10, 1);
    fs::set_permissions(root.join("private"), fs::Permissions::from_mode(0o700)).unwrap();
    let t = fresh(&root);
    let owner = t.dir(t.mounts()[0]).unwrap().uid;
    let stranger = Viewer { uid: owner.wrapping_add(4242), gids: vec![4242] };
    assert!(listed(&t, &stranger, None).is_empty());
    let me = Viewer { uid: owner, gids: vec![] };
    assert_eq!(listed(&t, &me, Some(owner)).len(), 1);
    remove_all(&root).unwrap();
}
