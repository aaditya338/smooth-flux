//! Compact, saved filename index for instant local file search with zero external indexer.
//!
//! Layout is struct-of-arrays (9 bytes per entry) with a flat interned UTF-8 name arena so
//! millions of paths fit in a few tens of megabytes and serialize directly to disk.
//! Invariant: for every node `i > 0`, `parent[i] < i` (and `parent[0] == u32::MAX`), which
//! guarantees acyclic parent walks without visited sets.

use crate::search::fold;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::cmp::Reverse;
use std::io::{BufWriter, Read, Write};
use std::path::Path;

pub const FLAG_DIR: u8 = 1;
pub const FLAG_HIDDEN: u8 = 2;
pub const FLAG_SYSTEM: u8 = 4;
pub const FLAG_DEAD: u8 = 8;

const MAGIC: &[u8; 8] = b"SFIX0001";
const HEADER_LEN: usize = 8 + 8 + 8 + 4 * 5;
const NO_PARENT: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub file_id: u64,
    pub flags: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub name: String,
    pub path: String,
    pub folder: bool,
    pub score: i32,
}

#[derive(Clone, Debug)]
pub struct NameIndex {
    pub root: String,
    pub journal_id: u64,
    pub next_usn: i64,
    parent: Vec<u32>,
    name_id: Vec<u32>,
    flags: Vec<u8>,
    names_data: Vec<u8>,
    names_off: Vec<u32>,
    /// Sorted by `file_id` for binary search during USN catch-up.
    dir_ids: Vec<(u64, u32)>,
    dead_count: usize,
}

/// Scratch builder that holds the string-interning table only while crawling or refreshing.
pub struct IndexBuilder {
    idx: NameIndex,
    intern: HashMap<String, u32>,
}

impl IndexBuilder {
    pub fn new(root: impl Into<String>, root_file_id: u64) -> Self {
        let root = normalize_root(&root.into());
        let mut dir_ids = Vec::new();
        if root_file_id != 0 {
            dir_ids.push((root_file_id, 0));
        }
        let idx = NameIndex {
            root,
            journal_id: 0,
            next_usn: 0,
            parent: vec![NO_PARENT],
            name_id: vec![0],
            flags: vec![FLAG_DIR],
            names_data: Vec::new(),
            names_off: vec![0, 0],
            dir_ids,
            dead_count: 0,
        };
        Self { idx, intern: HashMap::new() }
    }

    pub fn set_journal(&mut self, journal_id: u64, next_usn: i64) {
        self.idx.journal_id = journal_id;
        self.idx.next_usn = next_usn;
    }

    fn intern_name(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.intern.get(name) {
            return id;
        }
        let id = (self.idx.names_off.len() - 1) as u32;
        self.idx.names_data.extend_from_slice(name.as_bytes());
        self.idx.names_off.push(self.idx.names_data.len() as u32);
        self.intern.insert(name.to_owned(), id);
        id
    }

    /// Inserts all direct children of `dir_node`, returning `(child_node, name, file_id)` for
    /// directories that should be walked recursively.
    pub fn add_children(&mut self, dir_node: u32, entries: Vec<DirEntry>, parent_rel: &str) -> Vec<(u32, String)> {
        let mut subdirs = Vec::new();
        self.idx.parent.reserve(entries.len());
        self.idx.name_id.reserve(entries.len());
        self.idx.flags.reserve(entries.len());
        for e in entries {
            if e.name.is_empty() || e.name == "." || e.name == ".." {
                continue;
            }
            if self.idx.parent.len() >= u32::MAX as usize - 1 {
                break;
            }
            let nid = self.intern_name(&e.name);
            let node = self.idx.parent.len() as u32;
            self.idx.parent.push(dir_node);
            self.idx.name_id.push(nid);
            self.idx.flags.push(e.flags & !FLAG_DEAD);
            if e.flags & FLAG_DIR != 0 {
                let rel = join_rel(parent_rel, &e.name);
                if !should_skip_dir(&rel, &e.name) {
                    if e.file_id != 0 {
                        self.idx.dir_ids.push((e.file_id, node));
                    }
                    subdirs.push((node, rel));
                }
            }
        }
        subdirs
    }

    pub fn entry_count(&self) -> usize {
        self.idx.parent.len()
    }

    pub fn finish(mut self) -> NameIndex {
        drop(self.intern);
        self.idx.dir_ids.sort_unstable_by_key(|&(frn, node)| (frn, node));
        self.idx.dir_ids.dedup_by_key(|x| x.0);
        self.idx.parent.shrink_to_fit();
        self.idx.name_id.shrink_to_fit();
        self.idx.flags.shrink_to_fit();
        self.idx.names_data.shrink_to_fit();
        self.idx.names_off.shrink_to_fit();
        self.idx.dir_ids.shrink_to_fit();
        self.idx
    }
}

impl NameIndex {
    pub fn len(&self) -> usize {
        self.parent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parent.len() <= 1
    }

    pub fn unique_names(&self) -> usize {
        self.names_off.len().saturating_sub(1)
    }

    pub fn dead_count(&self) -> usize {
        self.dead_count
    }

    pub fn approx_bytes(&self) -> usize {
        self.parent.len() * 4
            + self.name_id.len() * 4
            + self.flags.len()
            + self.names_data.len()
            + self.names_off.len() * 4
            + self.dir_ids.len() * std::mem::size_of::<(u64, u32)>()
    }

    #[inline]
    fn name_bytes(&self, nid: u32) -> &[u8] {
        let i = nid as usize;
        let start = self.names_off[i] as usize;
        let end = self.names_off[i + 1] as usize;
        &self.names_data[start..end]
    }

    #[inline]
    fn name_str(&self, nid: u32) -> &str {
        // SAFETY: only valid UTF-8 strings are pushed into names_data, and load() validates all slices.
        unsafe { std::str::from_utf8_unchecked(self.name_bytes(nid)) }
    }

    pub fn is_alive(&self, mut node: u32) -> bool {
        if node as usize >= self.parent.len() {
            return false;
        }
        loop {
            if self.flags[node as usize] & FLAG_DEAD != 0 {
                return false;
            }
            let p = self.parent[node as usize];
            if p == NO_PARENT {
                return node == 0;
            }
            if p >= node {
                return false;
            }
            node = p;
        }
    }

    /// Relative path from `root` (e.g. `"Users\\aadit\\Downloads"`), or empty string for node 0.
    pub fn rel_path(&self, mut node: u32) -> String {
        if node == 0 || node as usize >= self.parent.len() {
            return String::new();
        }
        let mut parts = Vec::with_capacity(8);
        while node != 0 && node != NO_PARENT {
            parts.push(self.name_str(self.name_id[node as usize]));
            let p = self.parent[node as usize];
            if p >= node {
                break;
            }
            node = p;
        }
        parts.reverse();
        parts.join("\\")
    }

    pub fn full_path(&self, node: u32) -> String {
        let rel = self.rel_path(node);
        if rel.is_empty() {
            self.root.clone()
        } else {
            let mut out = String::with_capacity(self.root.len() + rel.len());
            out.push_str(&self.root);
            out.push_str(&rel);
            out
        }
    }

    /// Finds a live directory node matching a relative path such as `"Users\\aadit\\Downloads"`.
    pub fn find_dir_rel(&self, rel: &str) -> Option<u32> {
        let rel = rel.trim_matches('\\');
        if rel.is_empty() {
            return Some(0);
        }
        let segs: Vec<&str> = rel.split('\\').filter(|s| !s.is_empty()).collect();
        let mut cur = 0u32;
        for seg in segs {
            let mut found = None;
            for i in (cur as usize + 1)..self.parent.len() {
                if self.parent[i] == cur && self.flags[i] & (FLAG_DIR | FLAG_DEAD) == FLAG_DIR {
                    if eq_ascii_ci_or_fold(self.name_str(self.name_id[i]), seg) {
                        found = Some(i as u32);
                        break;
                    }
                }
            }
            cur = found?;
        }
        Some(cur)
    }

    pub fn dir_node_for_frn(&self, frn: u64) -> Option<u32> {
        let pos = self.dir_ids.binary_search_by_key(&frn, |x| x.0).ok()?;
        let node = self.dir_ids[pos].1;
        self.is_alive(node).then_some(node)
    }

    /// Collects live direct children for every directory in `dirs` in one linear scan.
    pub fn collect_children(&self, dirs: &HashSet<u32>) -> HashMap<u32, Vec<u32>> {
        let mut map: HashMap<u32, Vec<u32>> = HashMap::with_capacity(dirs.len());
        if dirs.is_empty() {
            return map;
        }
        for i in 1..self.parent.len() {
            if self.flags[i] & FLAG_DEAD != 0 {
                continue;
            }
            let p = self.parent[i];
            if dirs.contains(&p) {
                map.entry(p).or_default().push(i as u32);
            }
        }
        map
    }

    /// Applies fresh directory listings for a batch of dirty directories, marking removed entries
    /// dead and appending newly added entries (plus returning new non-skipped subdirectories to
    /// walk via `add_new_subdir_entries`).
    pub fn apply_dir_refreshes(&mut self, refreshes: Vec<(u32, Vec<DirEntry>)>) -> Vec<(u32, String)> {
        let dirty: HashSet<u32> = refreshes.iter().map(|&(d, _)| d).filter(|&d| self.is_alive(d)).collect();
        if dirty.is_empty() {
            return Vec::new();
        }
        let existing_map = self.collect_children(&dirty);
        let mut intern: Option<HashMap<String, u32>> = None;
        let mut new_dirs = Vec::new();
        let mut added_frns = Vec::new();

        for (dir_node, fresh) in refreshes {
            if !dirty.contains(&dir_node) {
                continue;
            }
            let parent_rel = self.rel_path(dir_node);
            let existing = existing_map.get(&dir_node).map(Vec::as_slice).unwrap_or(&[]);
            let mut by_name: HashMap<String, u32> = HashMap::with_capacity(existing.len());
            for &child in existing {
                by_name.insert(self.name_str(self.name_id[child as usize]).to_owned(), child);
            }

            let mut seen: HashSet<u32> = HashSet::with_capacity(fresh.len());
            for e in fresh {
                if e.name.is_empty() || e.name == "." || e.name == ".." {
                    continue;
                }
                if let Some(&child) = by_name.get(&e.name) {
                    seen.insert(child);
                    let was_dir = self.flags[child as usize] & FLAG_DIR != 0;
                    self.flags[child as usize] = e.flags & !FLAG_DEAD;
                    if !was_dir && e.flags & FLAG_DIR != 0 {
                        let rel = join_rel(&parent_rel, &e.name);
                        if !should_skip_dir(&rel, &e.name) {
                            if e.file_id != 0 {
                                added_frns.push((e.file_id, child));
                            }
                            new_dirs.push((child, rel));
                        }
                    }
                } else {
                    if self.parent.len() >= u32::MAX as usize - 1 {
                        break;
                    }
                    let table = intern.get_or_insert_with(|| self.build_intern_table());
                    let nid = intern_into(&mut self.names_data, &mut self.names_off, table, &e.name);
                    let node = self.parent.len() as u32;
                    self.parent.push(dir_node);
                    self.name_id.push(nid);
                    self.flags.push(e.flags & !FLAG_DEAD);
                    if e.flags & FLAG_DIR != 0 {
                        let rel = join_rel(&parent_rel, &e.name);
                        if !should_skip_dir(&rel, &e.name) {
                            if e.file_id != 0 {
                                added_frns.push((e.file_id, node));
                            }
                            new_dirs.push((node, rel));
                        }
                    }
                }
            }

            for &child in existing {
                if !seen.contains(&child) && self.flags[child as usize] & FLAG_DEAD == 0 {
                    self.flags[child as usize] |= FLAG_DEAD;
                    self.dead_count += 1;
                }
            }
        }

        if !added_frns.is_empty() {
            self.dir_ids.extend(added_frns);
            self.dir_ids.sort_unstable_by_key(|&(frn, node)| (frn, node));
            self.dir_ids.dedup_by_key(|x| x.0);
        }
        new_dirs
    }

    /// Appends recursively walked entries for newly created subdirectories returned by `apply_dir_refreshes`.
    pub fn append_subtree(&mut self, dir_node: u32, entries: Vec<DirEntry>, parent_rel: &str) -> Vec<(u32, String)> {
        let mut table = self.build_intern_table();
        self.append_subtree_with(dir_node, entries, parent_rel, &mut table)
    }

    pub fn append_subtree_with(
        &mut self,
        dir_node: u32,
        entries: Vec<DirEntry>,
        parent_rel: &str,
        table: &mut HashMap<String, u32>,
    ) -> Vec<(u32, String)> {
        if !self.is_alive(dir_node) || entries.is_empty() {
            return Vec::new();
        }
        let mut subdirs = Vec::new();
        let mut added_frns = Vec::new();
        for e in entries {
            if e.name.is_empty() || e.name == "." || e.name == ".." {
                continue;
            }
            if self.parent.len() >= u32::MAX as usize - 1 {
                break;
            }
            let nid = intern_into(&mut self.names_data, &mut self.names_off, table, &e.name);
            let node = self.parent.len() as u32;
            self.parent.push(dir_node);
            self.name_id.push(nid);
            self.flags.push(e.flags & !FLAG_DEAD);
            if e.flags & FLAG_DIR != 0 {
                let rel = join_rel(parent_rel, &e.name);
                if !should_skip_dir(&rel, &e.name) {
                    if e.file_id != 0 {
                        added_frns.push((e.file_id, node));
                    }
                    subdirs.push((node, rel));
                }
            }
        }
        if !added_frns.is_empty() {
            self.dir_ids.extend(added_frns);
            self.dir_ids.sort_unstable_by_key(|&(frn, node)| (frn, node));
            self.dir_ids.dedup_by_key(|x| x.0);
        }
        subdirs
    }

    /// Drops dead entries (and their subtrees) plus unreferenced unique names.
    pub fn compact_if_needed(&mut self) -> bool {
        if self.dead_count < 25_000 || self.dead_count.saturating_mul(4) < self.parent.len() {
            return false;
        }
        self.compact();
        true
    }

    pub fn compact(&mut self) {
        let n = self.parent.len();
        let mut remap = vec![NO_PARENT; n];
        let mut name_remap = vec![NO_PARENT; self.unique_names()];
        let mut new_parent = Vec::with_capacity(n.saturating_sub(self.dead_count));
        let mut new_name_id = Vec::with_capacity(new_parent.capacity());
        let mut new_flags = Vec::with_capacity(new_parent.capacity());
        let mut new_names_data = Vec::with_capacity(self.names_data.len());
        let mut new_names_off = Vec::with_capacity(self.names_off.len());
        new_names_off.push(0);
        new_names_off.push(0); // id 0 = ""
        name_remap[0] = 0;

        remap[0] = 0;
        new_parent.push(NO_PARENT);
        new_name_id.push(0);
        new_flags.push(FLAG_DIR);

        // Because parent[i] < i, a single forward pass visits every parent before its children.
        for i in 1..n {
            if self.flags[i] & FLAG_DEAD != 0 {
                continue;
            }
            let p = self.parent[i];
            if p >= i as u32 {
                continue;
            }
            let np = remap[p as usize];
            if np == NO_PARENT {
                continue;
            }
            let old_nid = self.name_id[i] as usize;
            let nnid = if name_remap[old_nid] != NO_PARENT {
                name_remap[old_nid]
            } else {
                let id = (new_names_off.len() - 1) as u32;
                new_names_data.extend_from_slice(self.name_bytes(old_nid as u32));
                new_names_off.push(new_names_data.len() as u32);
                name_remap[old_nid] = id;
                id
            };
            remap[i] = new_parent.len() as u32;
            new_parent.push(np);
            new_name_id.push(nnid);
            new_flags.push(self.flags[i]);
        }

        let mut new_dirs = Vec::with_capacity(self.dir_ids.len());
        for &(frn, old_node) in &self.dir_ids {
            if (old_node as usize) < n {
                let nn = remap[old_node as usize];
                if nn != NO_PARENT {
                    new_dirs.push((frn, nn));
                }
            }
        }
        self.parent = new_parent;
        self.name_id = new_name_id;
        self.flags = new_flags;
        self.names_data = new_names_data;
        self.names_off = new_names_off;
        self.dir_ids = new_dirs;
        self.dead_count = 0;
    }

    pub fn build_intern_table(&self) -> HashMap<String, u32> {
        let count = self.unique_names();
        let mut map = HashMap::with_capacity(count);
        for id in 1..count {
            map.insert(self.name_str(id as u32).to_owned(), id as u32);
        }
        map
    }

    /// Searches unique filenames first, then gathers top-`max` live entries matching all words.
    pub fn search(&self, query: &str, max: usize, user_rel: Option<&str>) -> Vec<SearchHit> {
        if max == 0 || self.parent.len() <= 1 {
            return Vec::new();
        }
        let tokens: Vec<QueryTok> = query
            .split_whitespace()
            .filter(|w| !w.is_empty())
            .map(QueryTok::new)
            .collect();
        if tokens.is_empty() {
            return Vec::new();
        }

        let num_names = self.unique_names();
        let mut scores = vec![0i16; num_names];
        let mut any_name = false;
        for nid in 1..num_names {
            let bytes = self.name_bytes(nid as u32);
            if let Some(s) = score_name(bytes, &tokens) {
                scores[nid] = s;
                any_name = true;
            }
        }
        if !any_name {
            return Vec::new();
        }

        let user_node = user_rel.and_then(|r| self.find_dir_rel(r));
        let win_node = self.find_dir_rel("Windows");
        let prog_node = self.find_dir_rel("Program Files");
        let prog86_node = self.find_dir_rel("Program Files (x86)");

        let mut heap: BinaryHeap<Reverse<(i32, u32)>> = BinaryHeap::with_capacity(max + 1);
        for i in 1..self.parent.len() {
            let f = self.flags[i];
            if f & FLAG_DEAD != 0 {
                continue;
            }
            let base = scores[self.name_id[i] as usize] as i32;
            if base == 0 {
                continue;
            }
            let mut adj = base;
            if f & FLAG_HIDDEN != 0 {
                adj -= 180;
            }
            if f & FLAG_SYSTEM != 0 {
                adj -= 240;
            }
            // Upper bound before checking ancestors (+150 user boost, -0 depth/system penalty).
            if heap.len() == max && adj + 150 <= heap.peek().unwrap().0 .0 {
                continue;
            }
            let Some((depth, in_user, in_win, in_prog)) = self.classify(i as u32, user_node, win_node, prog_node, prog86_node) else {
                continue;
            };
            if in_user {
                adj += 150;
            } else if in_win {
                adj -= 220;
            } else if in_prog {
                adj -= 120;
            }
            adj -= (depth as i32).min(24) * 3;
            if heap.len() < max {
                heap.push(Reverse((adj, i as u32)));
            } else if adj > heap.peek().unwrap().0 .0 {
                heap.pop();
                heap.push(Reverse((adj, i as u32)));
            }
        }

        let mut winners: Vec<(i32, u32)> = heap.into_iter().map(|Reverse(x)| x).collect();
        winners.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| self.name_bytes(self.name_id[a.1 as usize]).len().cmp(&self.name_bytes(self.name_id[b.1 as usize]).len())));
        winners
            .into_iter()
            .map(|(score, node)| SearchHit {
                name: self.name_str(self.name_id[node as usize]).to_owned(),
                path: self.full_path(node),
                folder: self.flags[node as usize] & FLAG_DIR != 0,
                score,
            })
            .collect()
    }

    /// Walks to root checking liveness, depth, and key ancestor buckets in one pass.
    #[inline]
    fn classify(
        &self,
        mut node: u32,
        user_node: Option<u32>,
        win_node: Option<u32>,
        prog_node: Option<u32>,
        prog86_node: Option<u32>,
    ) -> Option<(u32, bool, bool, bool)> {
        let (mut depth, mut in_user, mut in_win, mut in_prog) = (0u32, false, false, false);
        loop {
            if self.flags[node as usize] & FLAG_DEAD != 0 {
                return None;
            }
            if user_node == Some(node) {
                in_user = true;
            } else if win_node == Some(node) {
                in_win = true;
            } else if prog_node == Some(node) || prog86_node == Some(node) {
                in_prog = true;
            }
            let p = self.parent[node as usize];
            if p == NO_PARENT {
                return (node == 0).then_some((depth, in_user, in_win, in_prog));
            }
            if p >= node {
                return None;
            }
            depth += 1;
            node = p;
        }
    }

    /// Writes the index atomically via `<path>.tmp` + rename.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("idx.tmp");
        {
            let file = std::fs::File::create(&tmp)?;
            let mut w = BufWriter::with_capacity(256 * 1024, file);
            let root_bytes = self.root.as_bytes();
            w.write_all(MAGIC)?;
            w.write_all(&self.journal_id.to_le_bytes())?;
            w.write_all(&self.next_usn.to_le_bytes())?;
            w.write_all(&(root_bytes.len() as u32).to_le_bytes())?;
            w.write_all(&(self.parent.len() as u32).to_le_bytes())?;
            w.write_all(&(self.names_off.len() as u32).to_le_bytes())?;
            w.write_all(&(self.names_data.len() as u32).to_le_bytes())?;
            w.write_all(&(self.dir_ids.len() as u32).to_le_bytes())?;
            w.write_all(root_bytes)?;
            for &x in &self.parent {
                w.write_all(&x.to_le_bytes())?;
            }
            for &x in &self.name_id {
                w.write_all(&x.to_le_bytes())?;
            }
            w.write_all(&self.flags)?;
            for &x in &self.names_off {
                w.write_all(&x.to_le_bytes())?;
            }
            w.write_all(&self.names_data)?;
            for &(frn, node) in &self.dir_ids {
                w.write_all(&frn.to_le_bytes())?;
                w.write_all(&node.to_le_bytes())?;
            }
            w.flush()?;
        }
        std::fs::rename(&tmp, path)
    }

    pub fn load(path: &Path) -> Option<Self> {
        let mut buf = Vec::new();
        std::fs::File::open(path).ok()?.read_to_end(&mut buf).ok()?;
        Self::from_bytes(&buf)
    }

    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < HEADER_LEN || &buf[..8] != MAGIC {
            return None;
        }
        let r_u32 = |off: usize| Some(u32::from_le_bytes(buf.get(off..off + 4)?.try_into().ok()?));
        let r_u64 = |off: usize| Some(u64::from_le_bytes(buf.get(off..off + 8)?.try_into().ok()?));
        let journal_id = r_u64(8)?;
        let next_usn = i64::from_le_bytes(buf.get(16..24)?.try_into().ok()?);
        let root_len = r_u32(24)? as usize;
        let n_entries = r_u32(28)? as usize;
        let n_offs = r_u32(32)? as usize;
        let names_len = r_u32(36)? as usize;
        let n_dirs = r_u32(40)? as usize;
        if n_entries == 0 || n_offs < 2 || root_len > 1024 {
            return None;
        }
        let expected = HEADER_LEN
            .checked_add(root_len)?
            .checked_add(n_entries.checked_mul(9)?)?
            .checked_add(n_offs.checked_mul(4)?)?
            .checked_add(names_len)?
            .checked_add(n_dirs.checked_mul(12)?)?;
        if buf.len() != expected {
            return None;
        }
        let mut pos = HEADER_LEN;
        let root = std::str::from_utf8(&buf[pos..pos + root_len]).ok()?.to_owned();
        pos += root_len;

        let mut parent = Vec::with_capacity(n_entries);
        for _ in 0..n_entries {
            parent.push(r_u32(pos)?);
            pos += 4;
        }
        let mut name_id = Vec::with_capacity(n_entries);
        for _ in 0..n_entries {
            name_id.push(r_u32(pos)?);
            pos += 4;
        }
        let flags = buf[pos..pos + n_entries].to_vec();
        pos += n_entries;

        let mut names_off = Vec::with_capacity(n_offs);
        for _ in 0..n_offs {
            names_off.push(r_u32(pos)?);
            pos += 4;
        }
        let names_data = buf[pos..pos + names_len].to_vec();
        pos += names_len;

        let mut dir_ids = Vec::with_capacity(n_dirs);
        for _ in 0..n_dirs {
            let frn = r_u64(pos)?;
            let node = r_u32(pos + 8)?;
            if node as usize >= n_entries {
                return None;
            }
            dir_ids.push((frn, node));
            pos += 12;
        }

        // Validate structural invariants before exposing the index.
        if parent[0] != NO_PARENT || names_off[0] != 0 || *names_off.last()? as usize != names_len {
            return None;
        }
        let n_names = (n_offs - 1) as u32;
        for i in 0..n_offs - 1 {
            let (a, b) = (names_off[i] as usize, names_off[i + 1] as usize);
            if a > b || b > names_len || std::str::from_utf8(&names_data[a..b]).is_err() {
                return None;
            }
        }
        let mut dead_count = 0;
        for i in 0..n_entries {
            if i > 0 && parent[i] >= i as u32 {
                return None;
            }
            if name_id[i] >= n_names {
                return None;
            }
            if flags[i] & FLAG_DEAD != 0 {
                dead_count += 1;
            }
        }
        dir_ids.sort_unstable_by_key(|&(frn, node)| (frn, node));
        dir_ids.dedup_by_key(|x| x.0);

        Some(Self { root: normalize_root(&root), journal_id, next_usn, parent, name_id, flags, names_data, names_off, dir_ids, dead_count })
    }
}

fn intern_into(names_data: &mut Vec<u8>, names_off: &mut Vec<u32>, table: &mut HashMap<String, u32>, name: &str) -> u32 {
    if let Some(&id) = table.get(name) {
        return id;
    }
    let id = (names_off.len() - 1) as u32;
    names_data.extend_from_slice(name.as_bytes());
    names_off.push(names_data.len() as u32);
    table.insert(name.to_owned(), id);
    id
}

fn normalize_root(root: &str) -> String {
    let r = root.replace('/', "\\");
    if r.len() == 2 && r.ends_with(':') {
        format!("{r}\\")
    } else if r.len() == 3 && r.ends_with(":\\") {
        r
    } else {
        format!("{}\\", r.trim_end_matches('\\'))
    }
}

pub fn join_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        let mut out = String::with_capacity(parent.len() + 1 + name.len());
        out.push_str(parent);
        out.push('\\');
        out.push_str(name);
        out
    }
}

/// Shared skip policy used by the crawler, incremental refresher, and live watcher.
pub fn should_skip_dir(rel_path: &str, name: &str) -> bool {
    let rel = rel_path.trim_matches('\\');
    if rel.is_empty() {
        return false;
    }
    if name.eq_ignore_ascii_case(".git")
        || name.eq_ignore_ascii_case("node_modules")
        || name.eq_ignore_ascii_case("start menu")
    {
        return true;
    }
    // Root-level system directories.
    if !rel.contains('\\') {
        const ROOT_SKIP: [&str; 8] = [
            "$recycle.bin",
            "system volume information",
            "recovery",
            "config.msi",
            "msocache",
            "$winreagent",
            "$windows.~bt",
            "$windows.~ws",
        ];
        if ROOT_SKIP.iter().any(|s| name.eq_ignore_ascii_case(s)) {
            return true;
        }
    }
    // Windows internal directories full of manifests, caches, and hardlinked system files.
    const WIN_SKIP: [&str; 8] = [
        "windows\\winsxs",
        "windows\\installer",
        "windows\\softwaredistribution",
        "windows\\servicing",
        "windows\\assembly",
        "windows\\temp",
        "windows\\logs",
        "windows\\system32\\driverstore",
    ];
    if WIN_SKIP.iter().any(|p| rel.eq_ignore_ascii_case(p)) {
        return true;
    }
    // Per-user AppData caches (matches Smooth Flux's previous file-search filter).
    if name.eq_ignore_ascii_case("appdata") {
        let mut parts = rel.split('\\');
        if parts.next().is_some_and(|p| p.eq_ignore_ascii_case("users")) && parts.next().is_some() && parts.next().is_some_and(|p| p.eq_ignore_ascii_case("appdata")) {
            return true;
        }
    }
    false
}

/// True when any ancestor path segment of `rel_path` falls under a skipped directory.
pub fn is_under_skipped_dir(rel_path: &str) -> bool {
    let mut prefix = String::new();
    for seg in rel_path.split('\\').filter(|s| !s.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('\\');
        }
        prefix.push_str(seg);
        if should_skip_dir(&prefix, seg) {
            return true;
        }
    }
    false
}

struct QueryTok {
    ascii_lower: Option<Vec<u8>>,
    folded: Vec<char>,
}

impl QueryTok {
    fn new(raw: &str) -> Self {
        if raw.is_ascii() {
            let ascii_lower = raw.bytes().map(|b| b.to_ascii_lowercase()).collect();
            Self { ascii_lower: Some(ascii_lower), folded: Vec::new() }
        } else {
            let folded = raw.chars().map(fold).collect();
            Self { ascii_lower: None, folded }
        }
    }
}

fn score_name(bytes: &[u8], tokens: &[QueryTok]) -> Option<i16> {
    let ascii_name = bytes.is_ascii();
    let mut total = 0i32;
    if ascii_name {
        let stem_len = stem_len_ascii(bytes);
        for tok in tokens {
            let s = if let Some(q) = &tok.ascii_lower {
                score_token_ascii(bytes, stem_len, q)?
            } else {
                let name = std::str::from_utf8(bytes).ok()?;
                let folded: Vec<char> = name.chars().map(fold).collect();
                let stem = stem_char_len(name);
                score_token_chars(&folded, stem, &tok.folded)?
            };
            total += s;
        }
        total -= (bytes.len() as i32 / 4).min(120);
    } else {
        let name = std::str::from_utf8(bytes).ok()?;
        let folded: Vec<char> = name.chars().map(fold).collect();
        let stem = stem_char_len(name);
        for tok in tokens {
            let q_buf;
            let q = if let Some(a) = &tok.ascii_lower {
                q_buf = a.iter().map(|&b| b as char).collect::<Vec<_>>();
                &q_buf
            } else {
                &tok.folded
            };
            total += score_token_chars(&folded, stem, q)?;
        }
        total -= (folded.len() as i32 / 4).min(120);
    }
    Some(total.clamp(1, 30_000) as i16)
}

#[inline]
fn stem_len_ascii(name: &[u8]) -> usize {
    name.iter()
        .rposition(|&b| b == b'.')
        .filter(|&dot| dot > 0)
        .unwrap_or(name.len())
}

#[inline]
fn stem_char_len(name: &str) -> usize {
    let mut idx = 0;
    let mut last_dot = None;
    for ch in name.chars() {
        if ch == '.' && idx > 0 {
            last_dot = Some(idx);
        }
        idx += 1;
    }
    last_dot.unwrap_or(idx)
}

#[inline]
fn is_boundary_ascii(name: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let (prev, cur) = (name[i - 1], name[i]);
    !prev.is_ascii_alphanumeric() || (cur.is_ascii_uppercase() && prev.is_ascii_lowercase()) || (cur.is_ascii_digit() && !prev.is_ascii_digit())
}

fn score_token_ascii(name: &[u8], stem_len: usize, q: &[u8]) -> Option<i32> {
    let n = q.len();
    if n == 0 || n > name.len() {
        return None;
    }
    let mut best = None;
    for i in 0..=name.len() - n {
        if name[i..i + n].iter().zip(q).all(|(&a, &b)| a.to_ascii_lowercase() == b) {
            let s = if i == 0 && (n == name.len() || n == stem_len) {
                1000
            } else if i == 0 {
                800
            } else if is_boundary_ascii(name, i) {
                600
            } else {
                300 - i.min(40) as i32
            };
            best = best.max(Some(s + n as i32 * 4));
            if s >= 800 {
                break;
            }
        }
    }
    best
}

fn score_token_chars(name: &[char], stem_len: usize, q: &[char]) -> Option<i32> {
    let n = q.len();
    if n == 0 || n > name.len() {
        return None;
    }
    let mut best = None;
    for i in 0..=name.len() - n {
        if name[i..i + n] == *q {
            let boundary = i == 0 || !name[i - 1].is_alphanumeric() || (name[i].is_ascii_digit() && !name[i - 1].is_ascii_digit());
            let s = if i == 0 && (n == name.len() || n == stem_len) {
                1000
            } else if i == 0 {
                800
            } else if boundary {
                600
            } else {
                300 - i.min(40) as i32
            };
            best = best.max(Some(s + n as i32 * 4));
            if s >= 800 {
                break;
            }
        }
    }
    best
}

fn eq_ascii_ci_or_fold(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.chars().map(fold).eq(b.chars().map(fold))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, file_id: u64, flags: u8) -> DirEntry {
        DirEntry { name: name.into(), file_id, flags }
    }

    fn sample_index() -> NameIndex {
        let mut b = IndexBuilder::new("C:\\", 10);
        b.set_journal(77, 12345);
        let top = b.add_children(
            0,
            vec![
                entry("Users", 20, FLAG_DIR),
                entry("Windows", 30, FLAG_DIR),
                entry("Program Files", 40, FLAG_DIR),
                entry("$Recycle.Bin", 50, FLAG_DIR | FLAG_HIDDEN | FLAG_SYSTEM),
            ],
            "",
        );
        assert_eq!(top.len(), 3);
        let users = top[0].0;
        let win = top[1].0;
        let prog = top[2].0;
        let u_sub = b.add_children(users, vec![entry("aadit", 21, FLAG_DIR)], "Users");
        let aadit = u_sub[0].0;
        let docs_sub = b.add_children(
            aadit,
            vec![
                entry("Documents", 22, FLAG_DIR),
                entry("AppData", 23, FLAG_DIR | FLAG_HIDDEN),
                entry("Źródło.pdf", 24, 0),
            ],
            "Users\\aadit",
        );
        assert_eq!(docs_sub.len(), 1);
        b.add_children(
            docs_sub[0].0,
            vec![
                entry("Tax_2026.pdf", 25, 0),
                entry("tax.pdf", 26, 0),
                entry("syntax_notes.txt", 27, 0),
                entry(".hidden_tax.pdf", 28, FLAG_HIDDEN),
            ],
            "Users\\aadit\\Documents",
        );
        b.add_children(win, vec![entry("WinSxS", 31, FLAG_DIR), entry("tax.dll", 32, FLAG_SYSTEM)], "Windows");
        b.add_children(prog, vec![entry("tax_tool.exe", 41, 0)], "Program Files");
        b.finish()
    }

    #[test]
    fn searches_ranks_and_handles_accents_and_extensions() {
        let idx = sample_index();
        let hits = idx.search("tax", 10, Some("Users\\aadit"));
        assert!(!hits.is_empty());
        assert_eq!(hits[0].name, "tax.pdf");
        assert_eq!(hits[0].path, "C:\\Users\\aadit\\Documents\\tax.pdf");
        // User profile non-hidden match beats hidden and Windows/Program Files matches.
        let names: Vec<_> = hits.iter().map(|h| h.name.as_str()).collect();
        let pos = |n: &str| names.iter().position(|&x| x == n).unwrap();
        assert!(pos("tax.pdf") < pos("Tax_2026.pdf"));
        assert!(pos("Tax_2026.pdf") < pos(".hidden_tax.pdf"));
        assert!(pos("Tax_2026.pdf") < pos("tax.dll"));

        let pdfs = idx.search("tax 2026 pdf", 5, Some("Users\\aadit"));
        assert_eq!(pdfs.len(), 1);
        assert_eq!(pdfs[0].name, "Tax_2026.pdf");

        let accented = idx.search("zrodlo", 5, Some("Users\\aadit"));
        assert_eq!(accented.len(), 1);
        assert_eq!(accented[0].name, "Źródło.pdf");
    }

    #[test]
    fn skip_policy_blocks_system_and_cache_dirs_only() {
        assert!(should_skip_dir("$Recycle.Bin", "$Recycle.Bin"));
        assert!(should_skip_dir("Windows\\WinSxS", "WinSxS"));
        assert!(should_skip_dir("Users\\aadit\\AppData", "AppData"));
        assert!(should_skip_dir("Projects\\app\\node_modules", "node_modules"));
        assert!(should_skip_dir("Projects\\app\\.git", ".git"));
        assert!(is_under_skipped_dir("Users\\aadit\\AppData\\Local\\Temp\\x"));
        assert!(!should_skip_dir("Users\\aadit\\Documents", "Documents"));
        assert!(!should_skip_dir("Projects\\tax\\target\\release", "release"));
        assert!(!is_under_skipped_dir("Users\\aadit\\Downloads\\invoice.pdf"));
    }

    #[test]
    fn refresh_add_remove_and_compact() {
        let mut idx = sample_index();
        let docs = idx.find_dir_rel("Users\\aadit\\Documents").unwrap();
        let new_dirs = idx.apply_dir_refreshes(vec![(
            docs,
            vec![
                entry("Tax_2026.pdf", 25, 0),
                entry("Invoice_2027.pdf", 99, 0),
                entry("Receipts", 100, FLAG_DIR),
            ],
        )]);
        assert_eq!(new_dirs.len(), 1);
        idx.append_subtree(new_dirs[0].0, vec![entry("jan_receipt.pdf", 101, 0)], &new_dirs[0].1);

        assert!(idx.search("tax.pdf", 5, None).is_empty());
        assert_eq!(idx.search("invoice 2027", 5, None)[0].name, "Invoice_2027.pdf");
        assert_eq!(idx.search("jan_receipt", 5, None)[0].path, "C:\\Users\\aadit\\Documents\\Receipts\\jan_receipt.pdf");
        assert_eq!(idx.dir_node_for_frn(100), Some(new_dirs[0].0));

        // Removing parent directory hides subtree immediately.
        let aadit = idx.find_dir_rel("Users\\aadit").unwrap();
        idx.apply_dir_refreshes(vec![(aadit, vec![entry("Źródło.pdf", 24, 0)])]);
        assert!(idx.search("jan_receipt", 5, None).is_empty());

        idx.compact();
        assert_eq!(idx.dead_count(), 0);
        assert!(idx.search("jan_receipt", 5, None).is_empty());
        assert_eq!(idx.search("zrodlo", 5, None).len(), 1);
        assert!(idx.dir_node_for_frn(100).is_none());
    }

    #[test]
    fn save_load_roundtrip_and_corruption_rejection() {
        let idx = sample_index();
        let path = std::env::temp_dir().join(format!("smooth_flux_idx_test_{}.idx", std::process::id()));
        idx.save(&path).unwrap();
        let loaded = NameIndex::load(&path).expect("valid index loads");
        let _ = std::fs::remove_file(&path);
        assert_eq!(loaded.journal_id, 77);
        assert_eq!(loaded.next_usn, 12345);
        assert_eq!(loaded.len(), idx.len());
        assert_eq!(loaded.search("tax 2026", 5, Some("Users\\aadit"))[0].path, "C:\\Users\\aadit\\Documents\\Tax_2026.pdf");

        let mut bytes = std::fs::read(
            std::env::temp_dir().join(format!("smooth_flux_idx_bad_{}.idx", std::process::id())),
        )
        .unwrap_or_default();
        assert!(NameIndex::from_bytes(&bytes).is_none());
        bytes.extend_from_slice(b"SFIX0001garbage");
        assert!(NameIndex::from_bytes(&bytes).is_none());
    }
}
