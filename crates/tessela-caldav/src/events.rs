//! Events (VEVENT): what a calendar shows over a range, and the body to create
//! or update one.
//!
//! A recurring event reaches here already expanded by the server (the REPORT
//! asks for `<C:expand>`), one [`Event`] per occurrence, each with its
//! `recurrence_id`. An occurrence is read-only: putting it back would replace
//! the whole series with that one instance.

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use icalendar::{Calendar, CalendarComponent, CalendarDateTime, Component, DatePerhapsTime, EventLike};

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub uid: String,
    pub summary: String,
    /// Midnight UTC of the day, for an all-day event.
    pub start: DateTime<Utc>,
    /// Exclusive, as in iCalendar: an all-day event on the 8th ends on the 9th.
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub location: Option<String>,
    pub description: Option<String>,
    /// Set on an occurrence of a recurring event.
    pub recurrence_id: Option<DateTime<Utc>>,
}

/// What a caller gives to create or change an event: the uid is the server
/// resource's, so it is not chosen here.
#[derive(Debug, Clone, PartialEq)]
pub struct EventDraft {
    pub summary: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub location: Option<String>,
    pub description: Option<String>,
}

impl Event {
    pub fn is_occurrence(&self) -> bool {
        self.recurrence_id.is_some()
    }

    /// Whether any of it falls in `[from, to)`.
    pub fn overlaps(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> bool {
        self.start < to && self.end > from
    }
}

/// A time as UTC. A floating time (no zone) is read in this machine's zone, as
/// a calendar app would show it. `None` for a zone chrono-tz does not know.
fn utc(t: &DatePerhapsTime) -> Option<(DateTime<Utc>, bool)> {
    match t {
        DatePerhapsTime::Date(d) => Some((day(*d), true)),
        DatePerhapsTime::DateTime(CalendarDateTime::Utc(t)) => Some((*t, false)),
        DatePerhapsTime::DateTime(CalendarDateTime::Floating(t)) => Some((local(*t)?, false)),
        DatePerhapsTime::DateTime(t @ CalendarDateTime::WithTimezone { .. }) => Some((t.try_into_utc()?, false)),
    }
}

fn day(d: NaiveDate) -> DateTime<Utc> {
    d.and_hms_opt(0, 0, 0).unwrap().and_utc()
}

fn local(t: NaiveDateTime) -> Option<DateTime<Utc>> {
    Local.from_local_datetime(&t).earliest().map(|t| t.with_timezone(&Utc))
}

/// Every VEVENT in one resource's `calendar-data`. One that has no uid or no
/// start it can read is left out, not an error: the rest of the calendar
/// still shows.
pub fn parse_vevents(raw: &str) -> Result<Vec<Event>, String> {
    let calendar: Calendar = raw.parse().map_err(|e| format!("invalid iCalendar: {e}"))?;
    let mut out = Vec::new();
    for component in &calendar.components {
        let CalendarComponent::Event(e) = component else { continue };
        let (Some(uid), Some((start, all_day))) = (e.get_uid(), e.get_start().as_ref().and_then(utc)) else {
            log::debug!("a VEVENT without a uid or a start it can read was left out");
            continue;
        };
        let end = match e.get_end().as_ref().and_then(utc) {
            Some((end, _)) if end >= start => end,
            _ if all_day => start + Duration::days(1),
            _ => start,
        };
        out.push(Event {
            uid: uid.to_string(),
            summary: e.get_summary().unwrap_or_default().to_string(),
            start,
            end,
            all_day,
            location: e.get_location().filter(|s| !s.is_empty()).map(str::to_string),
            description: e.get_description().filter(|s| !s.is_empty()).map(str::to_string),
            recurrence_id: e.get_recurrence_id().as_ref().and_then(utc).map(|(t, _)| t),
        });
    }
    Ok(out)
}

/// One event as a whole `VCALENDAR`, the body a CalDAV `PUT` takes.
pub fn to_vevent_ics(uid: &str, draft: &EventDraft) -> String {
    let mut e = icalendar::Event::new();
    e.uid(uid).summary(&draft.summary).timestamp(Utc::now());
    if draft.all_day {
        let first = draft.start.date_naive();
        let last = draft.end.date_naive().max(first + Duration::days(1));
        e.starts(first).ends(last);
    } else {
        e.starts(draft.start).ends(draft.end.max(draft.start));
    }
    if let Some(l) = &draft.location {
        e.location(l);
    }
    if let Some(d) = &draft.description {
        e.description(d);
    }
    let mut cal = Calendar::new();
    cal.push(e.done());
    cal.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn a_timed_an_all_day_and_a_zoned_event_are_read_as_utc() {
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//t//EN\r\n\
BEGIN:VEVENT\r\nUID:a\r\nDTSTAMP:20261108T000000Z\r\nSUMMARY:Dentista\r\nDTSTART:20261108T130000Z\r\nDTEND:20261108T140000Z\r\nLOCATION:Rua X\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:b\r\nDTSTAMP:20261108T000000Z\r\nSUMMARY:Feriado\r\nDTSTART;VALUE=DATE:20261115\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:c\r\nDTSTAMP:20261108T000000Z\r\nSUMMARY:Aula\r\nDTSTART;TZID=America/Sao_Paulo:20261108T090000\r\nDTEND;TZID=America/Sao_Paulo:20261108T100000\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n";
        let events = parse_vevents(raw).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!((events[0].start, events[0].end), (at("2026-11-08T13:00:00Z"), at("2026-11-08T14:00:00Z")));
        assert_eq!(events[0].location.as_deref(), Some("Rua X"));
        assert!(events[1].all_day);
        assert_eq!((events[1].start, events[1].end), (at("2026-11-15T00:00:00Z"), at("2026-11-16T00:00:00Z")), "no DTEND: one day");
        assert_eq!(events[2].start, at("2026-11-08T12:00:00Z"), "São Paulo is UTC-3");
    }

    #[test]
    fn an_occurrence_says_so_and_one_without_a_start_is_left_out() {
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//t//EN\r\n\
BEGIN:VEVENT\r\nUID:r\r\nDTSTAMP:20261108T000000Z\r\nSUMMARY:Daily\r\nDTSTART:20261109T120000Z\r\nDTEND:20261109T121500Z\r\nRECURRENCE-ID:20261109T120000Z\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:x\r\nDTSTAMP:20261108T000000Z\r\nSUMMARY:Broken\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n";
        let events = parse_vevents(raw).unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].is_occurrence());
        assert!(events[0].overlaps(at("2026-11-09T00:00:00Z"), at("2026-11-10T00:00:00Z")));
        assert!(!events[0].overlaps(at("2026-11-10T00:00:00Z"), at("2026-11-11T00:00:00Z")));
    }

    #[test]
    fn a_draft_reads_back_as_the_event_it_describes() {
        let draft = EventDraft {
            summary: "Café, com a Ana".into(),
            start: at("2026-11-08T13:00:00Z"),
            end: at("2026-11-08T13:30:00Z"),
            all_day: false,
            location: Some("Padaria".into()),
            description: None,
        };
        let back = parse_vevents(&to_vevent_ics("u1", &draft)).unwrap();
        assert_eq!((back[0].uid.as_str(), back[0].summary.as_str()), ("u1", "Café, com a Ana"));
        assert_eq!((back[0].start, back[0].end), (draft.start, draft.end));
        assert_eq!(back[0].location.as_deref(), Some("Padaria"));

        let day = EventDraft { all_day: true, end: draft.start, ..draft };
        let back = parse_vevents(&to_vevent_ics("u2", &day)).unwrap();
        assert!(back[0].all_day);
        assert_eq!((back[0].start, back[0].end), (at("2026-11-08T00:00:00Z"), at("2026-11-09T00:00:00Z")));
    }
}
