use std::{fs::File, io::Read, path::Path};

use cynosure_contract::types::Value;
use cynosure_memory_store::MemoryStore;
use sha2::{Digest, Sha256};

use super::model::{record, text};
use crate::Result;

pub struct Transcript {
    member: String,
    digest: String,
    segments: Vec<(String, String)>,
    link: Option<String>,
}

impl Transcript {
    pub fn parse(member: &str, body: &str) -> Result<Self> {
        let body = body.trim_start_matches('\u{feff}');
        if !is_transcript(member) {
            return Err("not a transcript member".into());
        }
        let mut segments: Vec<(String, String)> = vec![];
        for line in body.lines() {
            let line = line.trim();
            if is_timecode(line) {
                segments.push((line.into(), String::new()));
            } else if !line.is_empty() {
                let (_, text) = segments
                    .last_mut()
                    .ok_or("missing first segment timecode")?;
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(line);
            }
        }
        if segments.is_empty() || segments.iter().any(|(_, s)| s.is_empty()) {
            return Err("empty transcript or segment".into());
        }
        Ok(Self {
            member: member.into(),
            digest: format!("{:x}", Sha256::digest(body)),
            segments,
            link: None,
        })
    }

    pub(super) fn from_segments(
        member: String,
        digest: String,
        segments: Vec<(String, String)>,
        link: String,
    ) -> Self {
        Self {
            member,
            digest,
            segments,
            link: Some(link),
        }
    }

    pub(super) fn source_id(&self, index: usize) -> String {
        format!("meeting:{}:{}#{}", self.digest, self.member, index + 1)
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    pub fn stage(&self, memory: &MemoryStore) -> Result<Value> {
        let mut segments = Vec::new();
        for (i, (time, content)) in self.segments.iter().enumerate() {
            let id = self.source_id(i);
            let mut body = format!("{time}\n{content}");
            if let Some(link) = &self.link {
                body.push_str("\n\n");
                body.push_str(link);
            }
            memory.put_source(&id, &body)?;
            segments.push(record([
                ("ref", text((i + 1).to_string())),
                ("time", text(time)),
                ("text", text(content)),
                ("source", text(id)),
            ]));
        }
        Ok(record([("segments", Value::List(segments))]))
    }
}

fn is_timecode(line: &str) -> bool {
    line.len() == 8
        && line.bytes().enumerate().all(|(i, b)| {
            if i == 2 || i == 5 {
                b == b':'
            } else {
                b.is_ascii_digit()
            }
        })
        && line.as_bytes()[3] <= b'5'
        && line.as_bytes()[6] <= b'5'
}

fn is_transcript(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.ends_with(".txt")
        && !name.ends_with("-summary.txt")
        && !name
            .split('/')
            .any(|part| part.starts_with('.') || part == "__macosx")
}

/// No extraction to disk; summary entries are never opened, even for validation.
pub fn load_archive(path: &Path) -> Result<Vec<Transcript>> {
    const MAX_BYTES: u64 = 512 * 1024;
    let mut zip = zip::ZipArchive::new(File::open(path)?)?;
    let mut transcripts = Vec::new();
    for i in 0..zip.len() {
        let member = zip.by_index(i)?;
        if !member.is_file() || !is_transcript(member.name()) {
            continue;
        }
        if transcripts.len() == 5 {
            return Err("expected exactly five transcripts".into());
        }
        let name = member.name().to_owned();
        if transcripts.iter().any(|t: &Transcript| t.member == name) {
            return Err("duplicate transcript member".into());
        }
        let mut body = Vec::new();
        member.take(MAX_BYTES + 1).read_to_end(&mut body)?;
        if body.len() as u64 > MAX_BYTES {
            return Err("transcript exceeds size limit".into());
        }
        transcripts.push(Transcript::parse(&name, std::str::from_utf8(&body)?)?);
    }
    if transcripts.len() != 5 {
        return Err("expected exactly five transcripts".into());
    }
    Ok(transcripts)
}
