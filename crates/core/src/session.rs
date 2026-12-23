//! Keeps each conversation in its own file, one JSON line per item, so it can be resumed.
use std::{fs::{self, File, OpenOptions}, io::{BufRead, BufReader, Write}, os::unix::fs::{DirBuilderExt, OpenOptionsExt}, path::{Path, PathBuf}, time::SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tensorai::{Item, Kind};

pub struct Session {
    pub id: String,
    path: PathBuf,
    /// Opened with the first item, so looking around leaves no empty files.
    file: Option<File>,
    cwd: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    Session { id: String, cwd: PathBuf },
    Item { item: Item },
    /// What came before was replaced by the items after this.
    Compacted,
}

/// A saved session, for a list to choose from.
#[derive(Clone, Debug)]
pub struct Summary {
    pub id: String,
    pub cwd: PathBuf,
    pub changed: SystemTime,
    /// The first thing that was asked.
    pub task: String,
}

impl Session {
    pub fn new(home: &Path, cwd: &Path) -> Self {
        let id = uuid::Uuid::now_v7().to_string();
        Self { path: home.join("sessions").join(format!("{id}.jsonl")), id, file: None, cwd: cwd.into() }
    }

    /// Opens a saved session, and gives back its conversation.
    pub fn open(home: &Path, id: &str) -> Result<(Self, Vec<Item>)> {
        if uuid::Uuid::parse_str(id).is_err() {
            bail!("\"{id}\" isn't a session's ID");
        }
        let path = home.join("sessions").join(format!("{id}.jsonl"));
        let (mut items, mut folder) = (Vec::new(), None);
        for line in BufReader::new(File::open(&path).with_context(|| format!("there's no session {id}"))?).lines() {
            // A line that was cut off when the computer stopped isn't worth losing the rest for.
            match serde_json::from_str(&line?) {
                Ok(Line::Session { cwd, .. }) => folder = Some(cwd),
                Ok(Line::Item { item }) => items.push(item),
                Ok(Line::Compacted) => items.clear(),
                Err(_) => {}
            }
        }
        let file = OpenOptions::new().append(true).open(&path)?;
        Ok((Self { id: id.into(), path, file: Some(file), cwd: folder.context("the session's file is damaged")? }, items))
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn add(&mut self, items: &[Item]) -> Result<()> {
        items.iter().try_for_each(|item| self.write(&Line::Item { item: item.clone() }))
    }

    pub fn replace(&mut self, items: &[Item]) -> Result<()> {
        self.write(&Line::Compacted)?;
        self.add(items)
    }

    fn write(&mut self, line: &Line) -> Result<()> {
        if self.file.is_none() {
            // Conversations can hold private code, so only this person can read them.
            fs::DirBuilder::new().recursive(true).mode(0o700).create(self.path.parent().context("no folder")?)?;
            self.file = Some(OpenOptions::new().create_new(true).append(true).mode(0o600).open(&self.path).context("can't save the session")?);
            self.write(&Line::Session { id: self.id.clone(), cwd: self.cwd.clone() })?;
        }
        let mut text = serde_json::to_string(line)?;
        text.push('\n');
        self.file.as_mut().context("no file")?.write_all(text.as_bytes()).context("can't save the session")
    }

    /// Saved sessions, the last used first. With `cwd`, only the ones from that folder.
    pub fn list(home: &Path, cwd: Option<&Path>) -> Vec<Summary> {
        let files = fs::read_dir(home.join("sessions")).into_iter().flatten().flatten();
        let mut found: Vec<Summary> = files.filter_map(|file| summary(&file.path())).filter(|s| cwd.is_none_or(|c| c == s.cwd)).collect();
        found.sort_by_key(|s| std::cmp::Reverse(s.changed));
        found
    }
}

fn summary(path: &Path) -> Option<Summary> {
    let mut lines = BufReader::new(File::open(path).ok()?).lines().map_while(Result::ok);
    let Ok(Line::Session { id, cwd }) = serde_json::from_str(&lines.next()?) else { return None };
    let task = lines.find_map(|line| match serde_json::from_str(&line) {
        Ok(Line::Item { item }) => said(&item).filter(|(role, _)| role == "user").map(|(_, text)| text),
        _ => None,
    })?;
    Some(Summary { id, cwd, changed: path.metadata().ok()?.modified().ok()?, task })
}

/// Who said something, and what.
pub fn said(item: &Item) -> Option<(String, String)> {
    match &item.kind {
        Kind::Message { role, content } => Some((role.clone(), content.iter().map(|part| part.text.as_str()).collect())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_resumes() {
        let (home, work) = (tempfile::tempdir().unwrap(), Path::new("/work"));
        let mut session = Session::new(home.path(), work);
        assert!(Session::list(home.path(), None).is_empty());
        session.add(&[Item::user("first"), Item::function_output("c1", "out")]).unwrap();
        session.replace(&[Item::user("short")]).unwrap();
        session.add(&[Item::user("next")]).unwrap();
        fs::OpenOptions::new().append(true).open(&session.path).unwrap().write_all(b"{\"type\":\"it").unwrap();

        let list = Session::list(home.path(), Some(work));
        assert_eq!((list.len(), list[0].task.as_str()), (1, "first"));
        assert!(Session::list(home.path(), Some(Path::new("/other"))).is_empty());
        let (opened, items) = Session::open(home.path(), &session.id).unwrap();
        assert_eq!(opened.cwd(), work);
        assert_eq!(items.iter().filter_map(said).map(|s| s.1).collect::<Vec<_>>(), ["short", "next"]);
        assert!(Session::open(home.path(), "../../etc/passwd").is_err());
    }
}
