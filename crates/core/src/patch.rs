//! Changes files with Codex's patch format:
//!
//! ```text
//! *** Begin Patch
//! *** Update File: src/main.rs
//! @@ fn main() {
//!  unchanged line
//! -old line
//! +new line
//! *** End Patch
//! ```
use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}};

use anyhow::{Context, Result, bail};

use crate::{Change, ChangeKind};

const MARKS: [&str; 4] = ["*** Add File: ", "*** Delete File: ", "*** Update File: ", "*** End Patch"];

#[derive(Debug, PartialEq)]
pub enum Hunk {
    Add { path: String, text: String },
    Delete { path: String },
    Update { path: String, to: Option<String>, chunks: Vec<Chunk> },
}

/// One place in a file.
#[derive(Debug, Default, PartialEq)]
pub struct Chunk {
    /// A line above the change, such as a function's name, which says where to look.
    under: Option<String>,
    lines: Vec<Line>,
    /// The old lines are the last ones in the file.
    at_end: bool,
}

#[derive(Debug, PartialEq)]
enum Line {
    Keep(String),
    Remove(String),
    Add(String),
}

pub fn parse(text: &str) -> Result<Vec<Hunk>> {
    let mut lines = text.trim().lines().map(|l| l.strip_suffix('\r').unwrap_or(l)).peekable();
    if lines.next().map(str::trim) != Some("*** Begin Patch") {
        bail!("the patch must start with \"*** Begin Patch\"");
    }
    let mut hunks = Vec::new();
    while let Some(line) = lines.next() {
        let line = line.trim_end();
        if line == "*** End Patch" {
            if hunks.is_empty() {
                bail!("the patch has no changes");
            }
            return Ok(hunks);
        } else if let Some(path) = line.strip_prefix("*** Add File: ") {
            let mut text = String::new();
            while let Some(line) = lines.next_if(|l| l.starts_with('+')) {
                text += &line[1..];
                text.push('\n');
            }
            if let Some(line) = lines.peek().filter(|l| !l.is_empty() && !MARKS.iter().any(|m| l.starts_with(m))) {
                bail!("in {path}, every line of a new file must start with +, but this one doesn't: {line}");
            }
            hunks.push(Hunk::Add { path: path.trim().into(), text });
        } else if let Some(path) = line.strip_prefix("*** Delete File: ") {
            hunks.push(Hunk::Delete { path: path.trim().into() });
        } else if let Some(path) = line.strip_prefix("*** Update File: ") {
            let to = lines.next_if(|l| l.starts_with("*** Move to: ")).map(|l| l["*** Move to: ".len()..].trim().to_string());
            let mut chunks: Vec<Chunk> = Vec::new();
            while let Some(line) = lines.next_if(|l| !MARKS.iter().any(|m| l.starts_with(m))) {
                if line == "@@" || line.starts_with("@@ ") {
                    chunks.push(Chunk { under: line.strip_prefix("@@ ").map(|l| l.trim_end().into()).filter(|l: &String| !l.is_empty()), ..Chunk::default() });
                    continue;
                }
                if chunks.is_empty() {
                    chunks.push(Chunk::default());
                }
                let chunk = chunks.last_mut().expect("one was just added");
                match line.split_at_checked(1) {
                    _ if line.trim_end() == "*** End of File" => chunk.at_end = true,
                    Some(("+", rest)) => chunk.lines.push(Line::Add(rest.into())),
                    Some(("-", rest)) => chunk.lines.push(Line::Remove(rest.into())),
                    Some((" ", rest)) => chunk.lines.push(Line::Keep(rest.into())),
                    None => chunk.lines.push(Line::Keep(String::new())),
                    _ => bail!("in {path}, each line must start with a space, + or -, but this one doesn't: {line}"),
                }
            }
            chunks.retain(|c| !c.lines.is_empty());
            if chunks.is_empty() && to.is_none() {
                bail!("the update to {path} has no changes");
            }
            hunks.push(Hunk::Update { path: path.trim().into(), to, chunks });
        } else if !line.is_empty() {
            bail!("expected \"*** Add File: \", \"*** Delete File: \", \"*** Update File: \" or \"*** End Patch\", not: {line}");
        }
    }
    bail!("the patch must end with \"*** End Patch\"")
}

/// The files a patch touches, for the screen. Nothing is read or changed.
pub fn changes(hunks: &[Hunk]) -> Vec<Change> {
    let change = |path: &String, kind| Change { path: path.clone(), kind };
    hunks
        .iter()
        .flat_map(|hunk| match hunk {
            Hunk::Add { path, .. } => vec![change(path, ChangeKind::Add)],
            Hunk::Delete { path } => vec![change(path, ChangeKind::Delete)],
            Hunk::Update { path, to: Some(to), .. } => vec![change(path, ChangeKind::Delete), change(to, ChangeKind::Add)],
            Hunk::Update { path, .. } => vec![change(path, ChangeKind::Update)],
        })
        .collect()
}

/// Makes every change, or none: the new files are worked out first, and a failed write puts the old ones back.
pub fn apply(text: &str, root: &Path) -> Result<Vec<Change>> {
    let hunks = parse(text)?;
    let mut files: BTreeMap<PathBuf, Option<Vec<u8>>> = BTreeMap::new();
    let read = |files: &BTreeMap<PathBuf, Option<Vec<u8>>>, path: &str| -> Result<String> {
        let full = root.join(path);
        let bytes = match files.get(&full) {
            Some(Some(bytes)) => bytes.clone(),
            Some(None) => bail!("{path} was deleted earlier in the patch"),
            None => fs::read(&full).with_context(|| format!("can't read {path}"))?,
        };
        String::from_utf8(bytes).with_context(|| format!("{path} isn't text"))
    };
    for hunk in &hunks {
        match hunk {
            Hunk::Add { path, text } => _ = files.insert(root.join(path), Some(text.clone().into_bytes())),
            Hunk::Delete { path } => {
                read(&files, path)?;
                files.insert(root.join(path), None);
            }
            Hunk::Update { path, to, chunks } => {
                let new = update(&read(&files, path)?, chunks).with_context(|| format!("can't change {path}"))?;
                if let Some(to) = to {
                    files.insert(root.join(path), None);
                    files.insert(root.join(to), Some(new.into_bytes()));
                } else {
                    files.insert(root.join(path), Some(new.into_bytes()));
                }
            }
        }
    }
    if files.iter().all(|(path, new)| fs::read(path).ok() == *new) {
        bail!("the patch changes nothing, because its old and new lines are the same");
    }
    write(&files)?;
    Ok(changes(&hunks))
}

fn write(files: &BTreeMap<PathBuf, Option<Vec<u8>>>) -> Result<()> {
    let mut done: Vec<(&PathBuf, Option<Vec<u8>>)> = Vec::new();
    for (path, new) in files {
        let old = match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                undo(done);
                return Err(e).with_context(|| format!("can't read {}", path.display()));
            }
        };
        let result = put(path, new.as_deref());
        done.push((path, old));
        if let Err(e) = result {
            undo(done);
            return Err(e).with_context(|| format!("can't write {}", path.display()));
        }
    }
    Ok(())
}

fn put(path: &Path, bytes: Option<&[u8]>) -> io::Result<()> {
    match bytes {
        Some(bytes) => {
            if let Some(folder) = path.parent() {
                fs::create_dir_all(folder)?;
            }
            fs::write(path, bytes)
        }
        None if path.symlink_metadata().is_err() => Ok(()),
        None => fs::remove_file(path),
    }
}

fn undo(done: Vec<(&PathBuf, Option<Vec<u8>>)>) {
    for (path, old) in done {
        let _ = put(path, old.as_deref());
    }
}

/// The file's text with every chunk in place. Chunks are in order, so each search starts after the last one.
fn update(text: &str, chunks: &[Chunk]) -> Result<String> {
    let windows = text.contains('\n') && text.matches('\n').count() == text.matches("\r\n").count();
    let text = if windows { text.replace("\r\n", "\n") } else { text.into() };
    let old: Vec<&str> = text.split_terminator('\n').collect();
    let mut new: Vec<&str> = Vec::new();
    let mut at = 0; // How much of the old text is already in the new one.
    for chunk in chunks {
        let wanted: Vec<&str> = chunk.lines.iter().filter_map(|l| if let Line::Keep(l) | Line::Remove(l) = l { Some(l.as_str()) } else { None }).collect();
        let mut from = at;
        if let Some(under) = &chunk.under {
            match find(&old, &[under], at, false) {
                Some(line) => from = line + 1,
                // Often it's a line number, as in git's patches. That's fine when there's only one place it can be.
                None if !wanted.is_empty() && find(&old, &wanted, at, false).is_some_and(|first| find(&old, &wanted, first + 1, false).is_none()) => {}
                None => bail!("no line matches: {under}"),
            }
        }
        let start = if wanted.is_empty() {
            // Only new lines: under the line it names, or at the end.
            if chunk.under.is_some() { from } else { old.len() }
        } else {
            // The line after @@ may also be the first line of the change.
            find(&old, &wanted, from, chunk.at_end)
                .or_else(|| find(&old, &wanted, at, chunk.at_end))
                .with_context(|| format!("these lines aren't in the file, or aren't in this order. Read the file again and copy them exactly:\n{}", wanted.join("\n")))?
        };
        new.extend(&old[at..start]);
        at = start;
        for line in &chunk.lines {
            match line {
                // The file's own line, even if the patch's spacing was a little off.
                Line::Keep(_) => new.push(old[at]),
                Line::Add(line) => {
                    new.push(line);
                    continue;
                }
                Line::Remove(_) => {}
            }
            at += 1;
        }
    }
    new.extend(&old[at..]);
    let mut text = new.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(if windows { text.replace('\n', "\r\n") } else { text })
}

/// Where `wanted` starts: exactly, then without the spaces at line ends, then without any around, then with plain quotes and dashes.
fn find(lines: &[&str], wanted: &[&str], from: usize, at_end: bool) -> Option<usize> {
    let last = lines.len().checked_sub(wanted.len())?;
    let ways: [fn(&str) -> String; 4] = [str::to_string, |s| s.trim_end().into(), |s| s.trim().into(), plain];
    for way in ways {
        let fits = |start: &usize| lines[*start..].iter().zip(wanted).all(|(a, b)| way(a) == way(b));
        if at_end && last >= from && fits(&last) {
            return Some(last);
        }
        if let Some(start) = (from..=last).find(fits) {
            return Some(start);
        }
    }
    None
}

fn plain(text: &str) -> String {
    text.trim()
        .chars()
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2018}'..='\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' => '"',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patched(text: &str, body: &str) -> Result<String> {
        let folder = tempfile::tempdir()?;
        fs::write(folder.path().join("a.txt"), text)?;
        apply(&format!("*** Begin Patch\n*** Update File: a.txt\n{body}\n*** End Patch"), folder.path())?;
        Ok(fs::read_to_string(folder.path().join("a.txt"))?)
    }

    #[test]
    fn adds_changes_moves_and_deletes() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        fs::write(at("old.txt"), "one\ntwo\n").unwrap();
        fs::write(at("gone.txt"), "x").unwrap();
        let patch = "*** Begin Patch\n*** Add File: new/deep.txt\n+hello\n+\n+world\n*** Update File: old.txt\n*** Move to: moved.txt\n@@\n one\n-two\n+2\n*** Delete File: gone.txt\n*** End Patch\n";
        let changes = apply(patch, folder.path()).unwrap();
        assert_eq!(fs::read_to_string(at("new/deep.txt")).unwrap(), "hello\n\nworld\n");
        assert_eq!(fs::read_to_string(at("moved.txt")).unwrap(), "one\n2\n");
        assert!(!at("old.txt").exists() && !at("gone.txt").exists());
        assert_eq!(changes.len(), 4);
    }

    #[test]
    fn finds_the_right_place() {
        let text = "fn a() {\n    x();\n}\nfn b() {\n    x();\n}\n";
        assert_eq!(patched(text, "@@ fn b() {\n-    x();\n+    y();").unwrap(), "fn a() {\n    x();\n}\nfn b() {\n    y();\n}\n");
        assert_eq!(patched(text, "@@ fn b() {\n fn b() {\n-    x();\n+    y();").unwrap(), "fn a() {\n    x();\n}\nfn b() {\n    y();\n}\n");
        assert_eq!(patched("a\nb\na\n", "@@\n-a\n+z\n*** End of File").unwrap(), "a\nb\nz\n");
        assert_eq!(patched("a\nb\nc\nd\n", "@@\n-a\n+1\n@@\n-c\n+3").unwrap(), "1\nb\n3\nd\n");
        assert_eq!(patched("a\nb\n", "@@ a\n+new").unwrap(), "a\nnew\nb\n");
        assert_eq!(patched("a\n", "+end").unwrap(), "a\nend\n");
        assert_eq!(patched("a\nb\n", "@@ -1,2 +1,2 @@\n a\n-b\n+c").unwrap(), "a\nc\n");
        assert!(patched("a\nb\na\nb\n", "@@ -1,2 +1,2 @@\n a\n-b\n+c").is_err(), "it could be either place");
    }

    #[test]
    fn forgives_spacing_but_keeps_the_files_own() {
        assert_eq!(patched("  a  \n\tb\n", "@@\n a\n-b\n+c").unwrap(), "  a  \nc\n");
        assert_eq!(patched("say “hi”\nx\n", "@@\n say \"hi\"\n-x\n+y").unwrap(), "say “hi”\ny\n");
        assert_eq!(patched("a\r\nb\r\n", "@@\n a\n-b\n+c").unwrap(), "a\r\nc\r\n");
        assert_eq!(patched("a\n\nb\n", "@@\n a\n\n-b\n+c").unwrap(), "a\n\nc\n");
    }

    #[test]
    fn changes_nothing_when_any_part_fails() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("a.txt"), "a\n").unwrap();
        fs::create_dir(folder.path().join("z")).unwrap();
        // The second write fails, because "z" is a folder.
        let error = apply("*** Begin Patch\n*** Update File: a.txt\n-a\n+b\n*** Add File: n.txt\n+n\n*** Add File: z\n+z\n*** End Patch", folder.path());
        assert!(error.is_err());
        assert_eq!(fs::read_to_string(folder.path().join("a.txt")).unwrap(), "a\n");
        assert!(!folder.path().join("n.txt").exists());
    }

    #[test]
    fn explains_what_is_wrong() {
        let error = |text| format!("{:#}", patched("a\n", text).unwrap_err());
        assert!(error("@@\n-missing\n+b").contains("Read the file again"));
        assert!(error("@@\nmissing\n+b").contains("must start with"));
        assert!(error("@@\n-a\n+a").contains("changes nothing"));
        assert!(error("@@ nowhere\n+b").contains("no line matches"));
        assert!(parse("*** Begin Patch\n*** Add File: a\nhi\n*** End Patch").unwrap_err().to_string().contains("start with +"));
        assert!(parse("hello").is_err() && parse("*** Begin Patch\n*** End Patch").is_err() && parse("*** Begin Patch\n*** Add File: a\n+a").is_err());
    }
}
