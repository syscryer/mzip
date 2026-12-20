//! 后台列举归档或磁盘目录。列表只保留索引，GPUI 按可见范围格式化行。
use super::{PathBuf, Prefs, backend_for};
use mzip_core::{ArchiveEntry, EntryKind, MzipError};
use std::collections::{HashMap, HashSet};
use std::time::UNIX_EPOCH;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Navigation {
    Open,
    NewTab,
    Back,
    Forward,
}
#[derive(Default)]
pub struct History {
    back: Vec<(PathBuf, String)>,
    forward: Vec<(PathBuf, String)>,
}
impl History {
    pub fn destination(&self, direction: Navigation) -> Option<&(PathBuf, String)> {
        match direction {
            Navigation::Back => self.back.last(),
            Navigation::Forward => self.forward.last(),
            _ => None,
        }
    }
    // Only advance after a successful load. History stores paths, never passwords or listings.
    fn commit(&mut self, direction: Navigation, current: (PathBuf, String)) {
        match direction {
            Navigation::Back => {
                self.back.pop();
                self.forward.push(current);
            }
            Navigation::Forward => {
                self.forward.pop();
                self.back.push(current);
            }
            Navigation::Open => {
                self.back.push(current);
                self.forward.clear();
            }
            Navigation::NewTab => {}
        }
    }
}

#[derive(Default)]
pub struct Tab {
    pub history: History,
    pub path: PathBuf,
    pub archive: bool,
    pub encoding: super::NameEncoding,
    pub password: Option<String>,
    pub prefix: String,
    pub files: Vec<ArchiveEntry>,
    folders: HashMap<String, Vec<usize>>,
    folded: Vec<String>,
    hidden: HashSet<usize>,
    pub rows: Vec<usize>,
    pub selected: HashSet<usize>,
    pub anchor: Option<usize>,
    pub query: String,
    pub sort: usize,
    pub reverse: bool,
    pub total: u64,
}
pub fn home(choice: usize) -> PathBuf {
    let user = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    if choice == 0 {
        mzip_platform::desktop_dir()
            .filter(|p| p.is_dir())
            .unwrap_or(user)
    } else {
        user
    }
}
fn extension(name: &str) -> &str {
    std::path::Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}
fn directory(name: String) -> ArchiveEntry {
    ArchiveEntry {
        name,
        kind: EntryKind::Directory,
        size: 0,
        compressed_size: 0,
        modified: None,
        crc32: None,
        is_encrypted: false,
    }
}
impl Tab {
    pub fn change_folder(&mut self, prefix: String, nav: Navigation) {
        if self.prefix != prefix {
            let previous = std::mem::replace(&mut self.prefix, prefix);
            self.history.commit(nav, (self.path.clone(), previous));
        }
    }
    pub fn inherit_history(&mut self, previous: &mut Self, nav: Navigation) {
        if previous.path.as_os_str().is_empty() || nav == Navigation::NewTab {
            return;
        }
        self.history = std::mem::take(&mut previous.history);
        if self.path == previous.path {
            if self.folders.contains_key(&previous.prefix) {
                self.prefix.clone_from(&previous.prefix);
            }
            self.sort = previous.sort;
            self.reverse = previous.reverse;
        } else {
            if let Some((_, prefix)) = self.history.destination(nav)
                && self.folders.contains_key(prefix)
            {
                self.prefix.clone_from(prefix);
            }
            self.history
                .commit(nav, (previous.path.clone(), previous.prefix.clone()));
        }
    }
    pub fn load(
        path: PathBuf,
        password: Option<String>,
        encoding: super::NameEncoding,
    ) -> Result<Self, MzipError> {
        let archive = !path.is_dir();
        let mut hidden = HashSet::new();
        let files = if archive {
            let backend = backend_for(&path)
                .ok_or_else(|| MzipError::UnsupportedFormat(path.display().to_string()))?;
            if backend.format() == mzip_core::ArchiveFormat::Zip {
                mzip_format_zip::ZipBackend.list_encoded(&path, encoding)?
            } else if let Some(p) = &password {
                backend.list_with_password(&path, p)?
            } else {
                backend.list(&path)?
            }
        } else {
            let mut files = Vec::new();
            for item in std::fs::read_dir(&path)
                .map_err(|_| MzipError::not_found(&path))?
                .flatten()
            {
                let Ok(meta) = item.metadata() else { continue };
                let Ok(name) = item.file_name().into_string() else {
                    continue;
                };
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if meta.file_attributes() & 2 != 0 {
                        hidden.insert(files.len());
                    }
                }
                if name.starts_with('.') {
                    hidden.insert(files.len());
                }
                let mut f = directory(name);
                if !meta.is_dir() {
                    f.kind = EntryKind::File;
                    f.size = meta.len();
                }
                f.modified = meta
                    .modified()
                    .ok()
                    .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs());
                files.push(f);
            }
            files
        };
        let mut tab = Self {
            path,
            archive,
            encoding,
            password,
            files,
            hidden,
            ..Self::default()
        };
        tab.index();
        Ok(tab)
    }
    fn index(&mut self) {
        let mut known = HashSet::new();
        for f in &mut self.files {
            if f.is_dir() {
                f.name.truncate(f.name.trim_end_matches('/').len());
                known.insert(f.name.clone());
            } else {
                self.total = self.total.saturating_add(f.size);
            }
        }
        let mut i = 0;
        while i < self.files.len() {
            let name = &self.files[i].name;
            if self.archive && name.split('/').any(|part| part.starts_with('.')) {
                self.hidden.insert(i);
            }
            self.folded.push(name.to_lowercase());
            let parent = name.rsplit_once('/').map_or("", |(p, _)| p);
            self.folders.entry(parent.to_owned()).or_default().push(i);
            if !parent.is_empty() && known.insert(parent.to_owned()) {
                self.files.push(directory(parent.to_owned()));
            }
            i += 1;
        }
    }
    pub fn filter(&mut self, query: String, p: &Prefs) {
        self.selected.clear();
        self.anchor = None;
        let q = if p.case {
            query.clone()
        } else {
            query.to_lowercase()
        };
        let prefix = if self.prefix.is_empty() {
            String::new()
        } else {
            format!("{}/", self.prefix)
        };
        let candidates = if q.is_empty() {
            self.folders.get(&self.prefix).cloned().unwrap_or_default()
        } else if !self.query.is_empty() && query.starts_with(&self.query) {
            std::mem::take(&mut self.rows)
        } else {
            (0..self.files.len()).collect()
        };
        self.rows = candidates
            .into_iter()
            .filter(|&i| {
                let f = &self.files[i];
                if !p.hidden && self.hidden.contains(&i) {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                let name = if p.case { &f.name } else { &self.folded[i] };
                f.name.starts_with(&prefix)
                    && (if p.full_path {
                        name.as_str()
                    } else {
                        name.rsplit('/').next().unwrap_or_default()
                    })
                    .contains(&q)
            })
            .collect();
        self.query = query;
        self.order();
    }
    pub fn order(&mut self) {
        self.rows.sort_unstable_by(|&a, &b| {
            let x = &self.files[a];
            let y = &self.files[b];
            let cmp = match self.sort {
                1 => x.size.cmp(&y.size),
                2 => x.compressed_size.cmp(&y.compressed_size),
                3 => x.modified.cmp(&y.modified),
                4 => extension(&self.folded[a]).cmp(extension(&self.folded[b])),
                _ => std::cmp::Ordering::Equal,
            }
            .then_with(|| self.folded[a].cmp(&self.folded[b]));
            y.is_dir()
                .cmp(&x.is_dir())
                .then(if self.reverse { cmp.reverse() } else { cmp })
        });
    }
    pub fn editable(&self) -> bool {
        !self.archive
            || (matches!(
                mzip_core::ArchiveFormat::detect(&self.path),
                Some(mzip_core::ArchiveFormat::Zip | mzip_core::ArchiveFormat::SevenZ)
            ) && (self.encoding == super::NameEncoding::Auto
                || mzip_core::ArchiveFormat::detect(&self.path)
                    != Some(mzip_core::ArchiveFormat::Zip))
                && self.path.extension().is_none_or(|ext| ext != "001"))
    }
    pub fn names(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|i| self.selected.contains(i))
            .map(|&i| self.files[i].name.clone())
            .collect()
    }
    pub fn label(&self) -> String {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn implicit_and_explicit() {
        let mut t = Tab {
            files: vec![
                directory("A/b/C/".into()),
                directory("A/".into()),
                directory("A/b/D/".into()),
            ],
            ..Tab::default()
        };
        t.index();
        let p = Prefs::default();
        t.filter(String::new(), &p);
        assert_eq!(t.files.len(), 4);
        assert_eq!(t.rows.len(), 1);
        t.prefix = "A".into();
        t.filter("c".into(), &p);
        assert_eq!(t.rows, [0]);
        t.filter(String::new(), &p);
        assert_eq!(t.rows, [3]);
    }
    #[test]
    fn navigation_preserves_archive_folder_and_branches() {
        let mut archive = Tab {
            path: "test.zip".into(),
            archive: true,
            ..Tab::default()
        };
        archive.change_folder("abc".into(), Navigation::Open);
        let mut disk = Tab {
            path: "dir".into(),
            ..Tab::default()
        };
        disk.inherit_history(&mut archive, Navigation::Open);
        let mut restored = Tab {
            path: "test.zip".into(),
            archive: true,
            ..Tab::default()
        };
        restored.folders.insert("abc".into(), vec![0]);
        restored.inherit_history(&mut disk, Navigation::Back);
        assert_eq!(restored.prefix, "abc");
        assert_eq!(
            restored.history.destination(Navigation::Forward).unwrap().0,
            PathBuf::from("dir")
        );
        restored.change_folder(String::new(), Navigation::Back);
        restored.change_folder("xyz".into(), Navigation::Open);
        assert!(restored.history.destination(Navigation::Forward).is_none());
    }
    #[test]
    fn large_index() {
        let mut t = Tab::default();
        for i in 0..100_000 {
            t.files.push(directory(format!("dir{}/File{i}", i / 100)));
        }
        t.index();
        let p = Prefs::default();
        t.filter(String::new(), &p);
        assert_eq!(t.rows.len(), 1000);
        t.filter("file99".into(), &p);
        t.filter("file9999".into(), &p);
        assert_eq!(t.rows.len(), 11);
    }
}
