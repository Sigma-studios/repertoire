//! Read-only questions asked of a tree: pruned size trees, listings, the
//! largest folders, and name search. All of them filter through a
//! [`Visibility`] so non-root clients only see what they could see anyway.

use crate::access::Visibility;
use crate::tree::{Id, Kind, Tree};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// A folder of a pruned tree. Folders below the threshold are folded into
/// their parent's `own`, so `size == own + sum(children sizes)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pruned {
    pub id: Id,
    pub size: u64,
    pub own: u64,
    pub children: Vec<Pruned>,
}

impl Tree {
    /// Folders of at least `min_bytes`, at most `max_depth` levels below `id`.
    pub fn pruned(&self, id: Id, min_bytes: u64, max_depth: u32, vis: &mut Visibility) -> Pruned {
        let size = self.size(id);
        let mut node = Pruned { id, size, own: size, children: Vec::new() };
        if max_depth == 0 || !vis.listable(id) {
            return node;
        }
        for &c in self.children(id) {
            if self.node(c).is_dir() && self.size(c) >= min_bytes.max(1) {
                let child = self.pruned(c, min_bytes, max_depth - 1, vis);
                node.own -= child.size;
                node.children.push(child);
            }
        }
        node.children.sort_by_key(|c| Reverse(c.size));
        node
    }

    /// Children of `id` split into directories and other entries, each
    /// sorted. Entries the viewer can't see are left out.
    pub fn listing(&self, id: Id, sort: Sort, vis: &mut Visibility) -> (Vec<Id>, Vec<Id>) {
        if !vis.listable(id) {
            return (Vec::new(), Vec::new());
        }
        let (mut dirs, mut files): (Vec<Id>, Vec<Id>) = self.children(id).iter().partition(|&&c| self.node(c).is_dir());
        for list in [&mut dirs, &mut files] {
            match sort {
                Sort::Name => {} // children are kept sorted by name
                Sort::Size => list.sort_by_key(|&c| Reverse(self.size(c))),
                Sort::Mtime => list.sort_by_key(|&c| Reverse(self.node(c).mtime)),
            }
        }
        (dirs, files)
    }

    /// The `n` largest folders under `id` that don't contain one another.
    ///
    /// Starting from the children of `id`: a folder whose largest subfolder
    /// holds at least half of it is just a wrapper, so it's replaced by its
    /// subfolders; then, while fewer than `n` folders are found, the largest
    /// one that has subfolders is split into them. What a split folder holds
    /// directly (its files) isn't a folder and isn't listed.
    pub fn top(&self, id: Id, n: usize, vis: &mut Visibility) -> Vec<Id> {
        let subdirs = |vis: &mut Visibility, d: Id| -> Vec<Id> {
            if !vis.listable(d) {
                return Vec::new();
            }
            self.children(d).iter().copied().filter(|&c| self.node(c).is_dir() && self.size(c) > 0).collect()
        };
        let mut frontier: Vec<Id> = Vec::new();
        let mut todo = subdirs(vis, id);
        // Unwrap wrappers.
        while let Some(d) = todo.pop() {
            let kids = subdirs(vis, d);
            let biggest = kids.iter().map(|&c| self.size(c)).max().unwrap_or(0);
            if biggest > 0 && biggest * 2 >= self.size(d) {
                todo.extend(kids);
            } else {
                frontier.push(d);
            }
        }
        // Split the largest until there are enough.
        let mut leaves = Vec::new();
        while frontier.len() + leaves.len() < n && !frontier.is_empty() {
            let (i, _) = frontier.iter().enumerate().max_by_key(|(_, &d)| self.size(d)).unwrap();
            let d = frontier.swap_remove(i);
            let kids = subdirs(vis, d);
            if kids.is_empty() {
                leaves.push(d);
            } else {
                let mut todo = kids;
                while let Some(k) = todo.pop() {
                    let gk = subdirs(vis, k);
                    let biggest = gk.iter().map(|&c| self.size(c)).max().unwrap_or(0);
                    if biggest > 0 && biggest * 2 >= self.size(k) {
                        todo.extend(gk);
                    } else {
                        frontier.push(k);
                    }
                }
            }
        }
        frontier.extend(leaves);
        frontier.sort_by_key(|&d| Reverse(self.size(d)));
        frontier.truncate(n);
        frontier
    }

    /// Entries whose name matches `query`, best first: exact name, then a
    /// word that ends the name (`.blend` in `scene.blend`), then prefix, then
    /// a match at a word start, then any substring. Ties go to
    /// shorter names, then larger sizes. Case-insensitive.
    pub fn search(&self, query: &str, under: Option<Id>, kinds: &[Kind], limit: usize, vis: &mut Visibility) -> Vec<(Id, Rank)> {
        self.search_counted(query, under, kinds, limit, vis).0
    }

    /// [`Tree::search`], with how many entries matched in all (visible ones
    /// only), however many `limit` kept.
    pub fn search_counted(&self, query: &str, under: Option<Id>, kinds: &[Kind], limit: usize, vis: &mut Visibility) -> (Vec<(Id, Rank)>, usize) {
        self.search_sorted(query, under, kinds, limit, SearchSort::default(), vis)
    }

    /// [`Tree::search_counted`], keeping and ordering the `limit` first
    /// matches by `sort`: the best ones, or the first by name, size or date
    /// among every match.
    pub fn search_sorted(&self, query: &str, under: Option<Id>, kinds: &[Kind], limit: usize, sort: SearchSort, vis: &mut Visibility) -> (Vec<(Id, Rank)>, usize) {
        let q = Query::new(query);
        if q.is_empty() {
            return (Vec::new(), 0);
        }
        let mut total = 0;
        // Max-heap of the worst kept result, so it can be evicted.
        let mut best: BinaryHeap<(SearchKey, Id)> = BinaryHeap::new();
        let mut consider = |id: Id, vis: &mut Visibility| {
            let n = self.node(id);
            if !kinds.is_empty() && !kinds.contains(&n.kind) {
                return;
            }
            let Some(rank) = q.rank(&n.name) else { return };
            if !vis.visible(id) {
                return;
            }
            total += 1;
            if limit == 0 {
                return;
            }
            let key = (self.search_key(id, rank, sort), id);
            if best.len() >= limit && best.peek().is_some_and(|w| key >= *w) {
                return;
            }
            best.push(key);
            if best.len() > limit {
                best.pop();
            }
        };
        match under {
            Some(root) => {
                let mut stack: Vec<Id> = self.children(root).to_vec();
                while let Some(id) = stack.pop() {
                    consider(id, vis);
                    stack.extend_from_slice(self.children(id));
                }
            }
            None => {
                for id in self.ids() {
                    if self.node(id).parent != crate::tree::ROOT {
                        consider(id, vis);
                    }
                }
            }
        }
        let mut out: Vec<_> = best.into_vec();
        out.sort();
        (out.into_iter().map(|(key, id)| (id, key.rank)).collect(), total)
    }

    /// Where a match of `rank` goes in results sorted by `sort` (lower
    /// first), so results from several trees can be merged.
    pub fn search_key(&self, id: Id, rank: Rank, sort: SearchSort) -> SearchKey {
        let n = self.node(id);
        let size = self.size(id);
        let first = match sort.by {
            None => First::Best,
            Some(by) => {
                // Names A→Z, sizes largest and dates newest first.
                let down = matches!(by, Sort::Size | Sort::Mtime) != sort.reversed;
                let num = |v: i128| First::Num(if down { -v } else { v });
                match by {
                    Sort::Name if down => First::NameDown(Reverse(name_key(&n.name))),
                    Sort::Name => First::Name(name_key(&n.name)),
                    Sort::Size => num(size as i128),
                    Sort::Mtime => num(n.mtime as i128),
                }
            }
        };
        SearchKey { first, rank, len: n.name.len(), size: Reverse(size) }
    }
}

/// Why a folder can go: what's in it is rebuilt or fetched again when needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Why {
    /// It holds a `CACHEDIR.TAG` (the Cache Directory Tagging spec): Cargo
    /// writes one in every target directory, a custom `CARGO_TARGET_DIR`
    /// included, as do other tools for their caches.
    CacheTag,
    /// `node_modules` beside a `package.json`.
    NodeModules,
    /// A Python virtual environment (it holds a `pyvenv.cfg`).
    Venv,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::CacheTag => "cache_tag",
            Why::NodeModules => "node_modules",
            Why::Venv => "venv",
        }
    }
}

impl Tree {
    /// Why the directory `id` can be deleted and rebuilt, if it can.
    pub fn reclaim_why(&self, id: Id) -> Option<Why> {
        let file = |dir: Id, name: &[u8]| self.child(dir, name).is_some_and(|c| self.node(c).kind == Kind::File);
        let n = self.node(id);
        if !n.is_dir() {
            return None;
        }
        if file(id, b"CACHEDIR.TAG") {
            Some(Why::CacheTag)
        } else if &*n.name == b"node_modules" && file(n.parent, b"package.json") {
            Some(Why::NodeModules)
        } else if file(id, b"pyvenv.cfg") {
            Some(Why::Venv)
        } else {
            None
        }
    }

    /// Regenerable folders below `under` (everywhere when `None`), the
    /// outermost only: nothing inside a match is looked at. With `owner`,
    /// only folders that uid owns (what it can delete); a match it doesn't
    /// own is skipped whole. Unordered; see [`Dir::newest`] for their age.
    ///
    /// [`Dir::newest`]: crate::tree::Dir::newest
    pub fn reclaimable(&self, under: Option<Id>, owner: Option<u32>, vis: &mut Visibility) -> Vec<(Id, Why)> {
        let mut out = Vec::new();
        let mut stack: Vec<Id> = match under {
            Some(root) => {
                if !vis.listable(root) {
                    return out;
                }
                self.children(root).to_vec()
            }
            None => self.mounts().to_vec(),
        };
        while let Some(id) = stack.pop() {
            let Some(d) = self.dir(id) else { continue };
            if !vis.visible(id) {
                continue;
            }
            if let Some(why) = self.reclaim_why(id) {
                if owner.is_none_or(|uid| d.uid == uid) {
                    out.push((id, why));
                }
                continue;
            }
            if vis.listable(id) {
                stack.extend(d.children.iter().copied().filter(|&c| self.node(c).is_dir()));
            }
        }
        out
    }
}

/// Case-insensitive, then the exact bytes to break ties.
fn name_key(name: &[u8]) -> Box<[u8]> {
    let mut k = name.to_ascii_lowercase();
    k.push(0);
    k.extend_from_slice(name);
    k.into()
}

/// Which matches a search keeps and in what order. `by: None`: the best
/// matches. Otherwise names A→Z, sizes largest and dates newest first
/// (`reversed` flips that), ties going to the better match.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchSort {
    pub by: Option<Sort>,
    pub reversed: bool,
}

/// A search result's place: lower comes first.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SearchKey {
    first: First,
    pub rank: Rank,
    len: usize,
    size: Reverse<u64>,
}

/// What a sorted search orders by before match quality. One search uses
/// one variant, so they never compare with each other.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum First {
    Best,
    /// A size or a date, negated to put the largest first.
    Num(i128),
    Name(Box<[u8]>),
    NameDown(Reverse<Box<[u8]>>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Name,
    /// Largest first.
    Size,
    /// Newest first.
    Mtime,
}

/// How well a name matches; lower is better.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rank {
    Exact,
    /// The name ends with the query, which starts a word there or starts
    /// with a separator itself: `.blend` in `scene.blend`, `pdf` in
    /// `report.pdf`. Above prefix, so `.blend` lists blend files before
    /// `.blender` folders, while `.conf` still finds `.config` after them.
    Suffix,
    Prefix,
    WordStart,
    Substring,
}

impl Rank {
    pub fn as_str(self) -> &'static str {
        match self {
            Rank::Exact => "exact",
            Rank::Suffix => "suffix",
            Rank::Prefix => "prefix",
            Rank::WordStart => "word",
            Rank::Substring => "substring",
        }
    }
}

/// How well `name` matches `query` (case-insensitive), the way
/// [`Tree::search`] ranks it. `None` when it doesn't match. For clients that
/// search without the daemon and want the same order.
pub fn rank(query: &str, name: &[u8]) -> Option<Rank> {
    let q = Query::new(query);
    if q.is_empty() {
        return None;
    }
    q.rank(name)
}

/// A lowercased query. ASCII is folded byte by byte, which is what makes a
/// linear scan over every name fast; non-ASCII names are folded through
/// `str::to_lowercase` only when the query itself isn't ASCII.
///
/// With a `*` (any run of characters) or `?` (one character) in it, it's a
/// pattern for the whole name instead: `*.blend`, `IMG_*2024*`. Every name it
/// matches ranks [`Rank::Exact`], so they come by length, then size.
struct Query {
    q: Vec<u8>,
    ascii: bool,
    glob: Option<Vec<char>>,
}

impl Query {
    fn new(s: &str) -> Query {
        let lower = s.to_lowercase();
        let glob = lower.contains(['*', '?']).then(|| lower.chars().collect());
        Query { q: lower.into_bytes(), ascii: s.is_ascii(), glob }
    }

    fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    fn rank(&self, name: &[u8]) -> Option<Rank> {
        if let Some(pattern) = &self.glob {
            let matched = if self.ascii && name.is_ascii() {
                glob(name, &self.q, |b| b.to_ascii_lowercase(), b'*', b'?')
            } else {
                let lower: Vec<char> = String::from_utf8_lossy(name).to_lowercase().chars().collect();
                glob(&lower, pattern, |c| c, '*', '?')
            };
            return matched.then_some(Rank::Exact);
        }
        if self.ascii {
            rank_folded(name, &self.q, |b| b.to_ascii_lowercase())
        } else {
            let lower = String::from_utf8_lossy(name).to_lowercase();
            // Word starts are judged on the original, which lowercasing
            // can shift for non-ASCII; good enough for ranking.
            rank_folded(lower.as_bytes(), &self.q, |b| b)
        }
    }
}

fn rank_folded(name: &[u8], q: &[u8], fold: impl Fn(u8) -> u8) -> Option<Rank> {
    if q.is_empty() || q.len() > name.len() {
        return None;
    }
    let end = name.len() - q.len();
    if end > 0 && name[end..].iter().zip(q).all(|(&a, &b)| fold(a) == b) && (word_start(name, end) || !q[0].is_ascii_alphanumeric()) {
        return Some(Rank::Suffix);
    }
    let mut found = false;
    let first = q[0];
    for p in 0..=name.len() - q.len() {
        if fold(name[p]) != first || !name[p + 1..p + q.len()].iter().zip(&q[1..]).all(|(&a, &b)| fold(a) == b) {
            continue;
        }
        if p == 0 {
            return Some(if q.len() == name.len() { Rank::Exact } else { Rank::Prefix });
        }
        if word_start(name, p) {
            return Some(Rank::WordStart);
        }
        found = true;
    }
    found.then_some(Rank::Substring)
}

/// Whether `pattern` matches all of `name`: `many` stands for any run, `one`
/// for any single item. Greedy with one backtrack point, so linear-ish.
fn glob<T: Copy + PartialEq>(name: &[T], pattern: &[T], fold: impl Fn(T) -> T, many: T, one: T) -> bool {
    let (mut n, mut p) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == many {
            back = Some((p, n));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == one || pattern[p] == fold(name[n])) {
            n += 1;
            p += 1;
        } else if let Some((bp, bn)) = back {
            // The last `many` takes one more item.
            p = bp + 1;
            n = bn + 1;
            back = Some((bp, bn + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == many)
}

/// After a separator, or a lower-to-upper case change (`camelCase`).
fn word_start(name: &[u8], p: usize) -> bool {
    let (a, b) = (name[p - 1], name[p]);
    !a.is_ascii_alphanumeric() && a < 0x80 || (a.is_ascii_lowercase() && b.is_ascii_uppercase()) || (a.is_ascii_alphabetic() && b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(name: &str, q: &str) -> Option<Rank> {
        Query::new(q).rank(name.as_bytes())
    }

    #[test]
    fn globs_match_whole_names() {
        assert_eq!(r("Newton.BLEND", "*.blend"), Some(Rank::Exact));
        assert_eq!(r(".blend", "*.blend"), Some(Rank::Exact));
        assert_eq!(r(".blender", "*.blend"), None);
        assert_eq!(r("IMG_0042_2024-07.jpg", "img_*2024*"), Some(Rank::Exact));
        assert_eq!(r("IMG_0042.jpg", "img_*2024*"), None);
        assert_eq!(r("a1.txt", "a?.txt"), Some(Rank::Exact));
        assert_eq!(r("a12.txt", "a?.txt"), None);
        assert_eq!(r("Été.mp4", "?té.*"), Some(Rank::Exact));
        assert_eq!(r("abcbcd", "a*bcd"), Some(Rank::Exact));
        assert_eq!(r("anything", "*"), Some(Rank::Exact));
        assert_eq!(r("", "*"), Some(Rank::Exact));
        assert_eq!(r("x", ""), None);
    }

    #[test]
    fn public_rank_matches() {
        assert_eq!(rank("steam", b"steamapps"), Some(Rank::Prefix));
        assert_eq!(rank("", b"x"), None);
    }

    #[test]
    fn ranks() {
        assert_eq!(r("Steam", "steam"), Some(Rank::Exact));
        assert_eq!(r("steamapps", "steam"), Some(Rank::Prefix));
        assert_eq!(r("my-steam-games", "steam"), Some(Rank::WordStart));
        assert_eq!(r("MySteam", "steam"), Some(Rank::Suffix));
        assert_eq!(r("MySteamApp", "steam"), Some(Rank::WordStart));
        assert_eq!(r("mysteam", "steam"), Some(Rank::Substring));
        assert_eq!(r("mysteam_steam", "steam"), Some(Rank::Suffix));
        assert_eq!(r("mysteam_steamy", "steam"), Some(Rank::WordStart));
        assert_eq!(r("stea", "steam"), None);
        assert_eq!(r("Newton.blend", ".blend"), Some(Rank::Suffix));
        assert_eq!(r(".blender", ".blend"), Some(Rank::Prefix));
        assert_eq!(r("nginx.conf", ".conf"), Some(Rank::Suffix));
        assert_eq!(r(".config", ".conf"), Some(Rank::Prefix));
        assert_eq!(r("report.PDF", "pdf"), Some(Rank::Suffix));
        assert_eq!(r("my-steam", "steam"), Some(Rank::Suffix));
        assert_eq!(r("mysteam", "steam"), Some(Rank::Substring));
        assert_eq!(r("photos-ÉTÉ", "été"), Some(Rank::Suffix));
        assert_eq!(r("Été 2024.mp4", "été"), Some(Rank::Prefix));
    }
}
