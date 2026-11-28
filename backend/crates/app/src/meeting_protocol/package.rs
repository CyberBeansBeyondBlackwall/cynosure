use std::{fs::File, io::Read, path::Path};

use chrono::{DateTime, FixedOffset};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Transcript;
use crate::Result;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MeetingPackage {
    meeting_id: String,
    pub(super) status: Status,
    pub(super) meeting: Meeting,
    #[serde(default)]
    segments: Vec<Segment>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_speech: bool,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Complete,
    Partial,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Meeting {
    pub platform: Platform,
    pub link: String,
    pub title: String,
    #[serde(with = "wire_time")]
    pub start: DateTime<FixedOffset>,
    #[serde(with = "wire_time")]
    pub end: DateTime<FixedOffset>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Platform {
    MtsLink,
    Telemost,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Segment {
    start: f64,
    end: f64,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    speaker: Option<String>,
}

pub(super) fn timestamp(field: &str, value: &str) -> Result<DateTime<FixedOffset>> {
    if !cynosure_base_types::timestamp_is_valid(value) {
        return Err(format!("meeting {field} must be RFC 3339 with a time offset").into());
    }
    Ok(DateTime::parse_from_rfc3339(value)?)
}

mod wire_time {
    use super::*;
    use serde::{Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(
        at: &DateTime<FixedOffset>,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&at.to_rfc3339())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<DateTime<FixedOffset>, D::Error> {
        timestamp("time", &String::deserialize(d)?).map_err(D::Error::custom)
    }
}

impl Meeting {
    pub(super) fn validate(&self) -> Result<()> {
        if self.title.trim().is_empty() {
            return Err("meeting title is required".into());
        }
        if self.start >= self.end {
            return Err("meeting end must follow start".into());
        }
        self.link_url()?;
        Ok(())
    }

    pub(super) fn link_url(&self) -> Result<reqwest::Url> {
        reqwest::Url::parse(&self.link)
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .ok_or_else(|| "meeting link must be an HTTPS URL without credentials".into())
    }

    pub(super) fn in_zone(&mut self, zone: Tz) {
        self.start = self.start.with_timezone(&zone).fixed_offset();
        self.end = self.end.with_timezone(&zone).fixed_offset();
    }
}

impl MeetingPackage {
    pub fn read(path: &Path) -> Result<Self> {
        const MAX_BYTES: u64 = 4 * 1024 * 1024;
        let mut body = String::new();
        File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_string(&mut body)?;
        if body.len() as u64 > MAX_BYTES {
            return Err("meeting package exceeds 4 MiB".into());
        }
        Self::parse(&body)
    }

    pub fn parse(body: &str) -> Result<Self> {
        let mut package: Self =
            serde_json::from_str(body.trim_start_matches('\u{feff}')).map_err(|error| {
                format!(
                    "invalid meeting package JSON (check ID, status, meeting and segments): {error}"
                )
            })?;
        if !valid_id(&package.meeting_id) {
            return Err(
                "invalid meeting_id: use up to 96 letters, digits, hyphens or underscores".into(),
            );
        }
        package.meeting.validate()?;
        if package.no_speech {
            package.segments.clear();
        }
        for (i, segment) in package.segments.iter_mut().enumerate() {
            segment.text = segment.text.trim().to_owned();
            if !segment.start.is_finite()
                || !segment.end.is_finite()
                || segment.start < 0.0
                || segment.end <= segment.start
                || segment.end >= u64::MAX as f64
                || segment.text.is_empty()
            {
                return Err(format!(
                    "meeting segment {} needs nonempty text and finite seconds with 0 <= start < end",
                    i + 1
                ).into());
            }
        }
        // The offsets describe the recording and can extend past the scheduled end.
        package.segments.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(package)
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.status == Status::Complete
    }

    pub(super) fn has_audio(&self) -> bool {
        self.extra.contains_key("audio")
    }

    pub fn meeting_id(&self) -> &str {
        &self.meeting_id
    }

    pub(crate) fn complete_before(&self, at: DateTime<FixedOffset>) -> bool {
        self.is_complete() && self.meeting.end < at
    }

    pub fn in_zone(&mut self, zone: Tz) {
        self.meeting.in_zone(zone);
    }

    pub fn transcript(&self) -> Result<Transcript> {
        let digest = Sha256::digest(serde_json::to_vec(&(&self.meeting, &self.segments))?);
        let segments = self
            .segments
            .iter()
            .map(|segment| {
                let s = segment.start.floor() as u64;
                (
                    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
                    segment.text.clone(),
                )
            })
            .collect();
        Ok(Transcript::from_segments(
            format!("{}-meeting.json", self.meeting_id),
            format!("{digest:x}"),
            segments,
            self.meeting.link.clone(),
        ))
    }
}

fn valid_id(id: &str) -> bool {
    (1..=96).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
