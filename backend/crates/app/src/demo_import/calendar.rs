use time::{OffsetDateTime, PrimitiveDateTime, UtcOffset, macros::format_description};

use super::MOSCOW;
use crate::Result;

pub(super) struct Meeting<'a> {
    pub uid: String,
    pub original: &'a str,
    pub summary: String,
    pub start: OffsetDateTime,
    pub end: OffsetDateTime,
    pub attendees: Vec<String>,
    pub organizer: Option<String>,
    pub about: String,
}

/// Read the single calendar's standalone VEVENTs; preserve each original block.
/// Unfold before decoding the few supported properties, not before saving it.
pub(super) fn parse(input: &str) -> Result<Vec<Meeting<'_>>> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    if input.lines().next() != Some("BEGIN:VCALENDAR")
        || input.lines().last() != Some("END:VCALENDAR")
    {
        return Err("calendar.ics: invalid calendar envelope".into());
    }
    let mut offset = 0;
    let mut start = None;
    let mut meetings = Vec::new();
    for segment in input.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        match line {
            "BEGIN:VEVENT" if start.is_none() => start = Some(offset),
            "END:VEVENT" => {
                let from = start.take().ok_or("calendar.ics: unexpected event end")?;
                meetings.push(event(&input[from..offset + segment.len()])?);
            }
            _ if start.is_some() && (line.starts_with("BEGIN:") || line.starts_with("END:")) => {
                return Err("calendar.ics: nested components are unsupported".into());
            }
            _ => (),
        }
        offset += segment.len();
    }
    if start.is_some() {
        return Err("calendar.ics: unclosed event".into());
    }
    Ok(meetings)
}

pub(super) fn event(original: &str) -> Result<Meeting<'_>> {
    let mut lines: Vec<String> = Vec::new();
    for line in original.lines() {
        if let Some(suffix) = line.strip_prefix([' ', '\t']) {
            lines
                .last_mut()
                .ok_or("calendar.ics: invalid folded line")?
                .push_str(suffix);
        } else {
            lines.push(line.into());
        }
    }
    let (mut uid, mut summary, mut start, mut end) = (None, None, None, None);
    let mut attendees = Vec::new();
    let mut organizer = None;
    let mut about = None;
    for line in lines.iter().skip(1).take(lines.len() - 2) {
        // Quoted parameters can themselves contain colons.
        let mut quoted = false;
        let i = line
            .find(|ch| {
                if ch == '"' {
                    quoted = !quoted;
                }
                ch == ':' && !quoted
            })
            .ok_or("calendar.ics: invalid property")?;
        let (key, value) = (&line[..i], &line[i + 1..]);
        let (name, parameters) = key.split_once(';').unwrap_or((key, ""));
        match name.to_ascii_uppercase().as_str() {
            "UID" if uid.is_none() => uid = Some(decode(value)),
            "SUMMARY" if summary.is_none() => summary = Some(decode(value)),
            "DTSTART" if start.is_none() => start = Some(date_time(parameters, value)?),
            "DTEND" if end.is_none() => end = Some(date_time(parameters, value)?),
            "DESCRIPTION" if about.is_none() => about = Some(decode(value)),
            "ORGANIZER" if organizer.is_none() => {
                organizer = mailbox(value).map(str::to_owned);
            }
            "ATTENDEE" => {
                let address = mailbox(value).unwrap_or("");
                attendees.push(address.into());
            }
            "UID" | "SUMMARY" | "DTSTART" | "DTEND" => {
                return Err("calendar.ics: repeated event property".into());
            }
            "RRULE" | "RDATE" | "EXDATE" | "RECURRENCE-ID" => {
                return Err("calendar.ics: recurring events are unsupported".into());
            }
            _ => (),
        }
    }
    let start = start.ok_or("calendar.ics: missing start")?;
    let end = end.ok_or("calendar.ics: missing end")?;
    if end <= start {
        return Err("calendar.ics: end must follow start".into());
    }
    Ok(Meeting {
        uid: uid.ok_or("calendar.ics: missing UID")?,
        original,
        summary: summary.ok_or("calendar.ics: missing summary")?,
        start,
        end,
        attendees,
        organizer,
        about: about.unwrap_or_default(),
    })
}

fn mailbox(uri: &str) -> Option<&str> {
    uri.get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
        .map(|_| &uri[7..])
}

fn date_time(parameters: &str, value: &str) -> Result<OffsetDateTime> {
    if !parameters.is_empty() && !parameters.eq_ignore_ascii_case("VALUE=DATE-TIME") {
        return Err("calendar.ics: only floating and UTC date-times are supported".into());
    }
    let (value, offset) = value
        .strip_suffix('Z')
        .map_or((value, MOSCOW), |v| (v, UtcOffset::UTC));
    let time = PrimitiveDateTime::parse(
        value,
        format_description!("[year][month][day]T[hour][minute][second]"),
    )
    .map_err(|_| "calendar.ics: invalid event date-time")?;
    Ok(time.assume_offset(offset))
}

fn decode(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(ch @ ('\\' | ',' | ';')) => out.push(ch),
            other => {
                out.push('\\');
                out.extend(other);
            }
        }
    }
    out
}
