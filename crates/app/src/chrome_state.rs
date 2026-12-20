//! The chrome component state: interaction state of the interface around the
//! grid (toast, menu, pointer, drags and wheel).

use std::time::{Duration, Instant};

use crate::render::{Severity, ToastText};

struct Toast {
    title: String,
    /// Second level: the line and the key, the path, the text the program sent.
    detail: String,
    severity: Severity,
    /// How long it stays. Comes from the severity — a receipt is read faster
    /// than an error — except for a notification, which keeps the time the badge
    /// floor assumes.
    life: Duration,
    since: Instant,
    /// How many equal messages arrived in a row (the toast adds up, it does not
    /// stack).
    times: u32,
}

impl Toast {
    fn new(title: &str, detail: &str, severity: Severity) -> Toast {
        Toast {
            title: title.to_string(),
            detail: detail.to_string(),
            severity,
            life: match severity {
                Severity::Ok | Severity::Info => TOAST_OK,
                Severity::Warn | Severity::Err => TOAST_LONG,
            },
            since: Instant::now(),
            times: 1,
        }
    }

    /// Same words twice in a row: it is the same notice, and the count is what
    /// grew. The clock is **not** restarted — a program repeating itself must not
    /// pin the box to the screen (`B8`).
    fn same(&self, title: &str, detail: &str) -> bool {
        self.title == title && self.detail == detail
    }

    fn expired(&self) -> bool {
        self.since.elapsed() > self.life
    }
}

/// A receipt is read in a glance: 3 s. A warning or an error carries something to
/// read and act on: 10 s. No key takes the toast out — a notice that vanishes
/// before it can be read is a notice that was never delivered — but a click does,
/// because that is the owner saying they have read it.
const TOAST_OK: Duration = Duration::from_secs(3);
const TOAST_LONG: Duration = Duration::from_secs(10);

pub(crate) struct Chrome {
    /// Notice on screen (config error, notification). One at a time: it goes away
    /// alone, with a click, or gives its turn to the next one.
    toast: Option<Toast>,
    /// Notices that arrived while another one was on screen (the python's
    /// revealer had the same queue: an aviso does not overwrite the one being
    /// read).
    toast_queue: Vec<Toast>,
}

impl Chrome {
    pub(crate) fn new() -> Chrome {
        Chrome {
            toast: None,
            toast_queue: Vec::new(),
        }
    }

    /// Shows a notice on screen: a title, an optional detail and a shade. An
    /// equal message in a row becomes a count ("×3"), not a second box — whoever
    /// saves the file ten times does not want ten notices.
    ///
    /// A **different** notice does not overwrite the one being read: it waits in
    /// the queue and takes the screen when its turn comes.
    pub(crate) fn toast(&mut self, title: &str, detail: &str, severity: Severity) {
        self.toast_for(title, detail, severity, None);
    }

    /// Same, with the time on screen chosen by the caller. A notification keeps
    /// the 8 s the badge floor assumes, which is neither the receipt's 3 s nor
    /// the error's 10 s.
    pub(crate) fn toast_for(
        &mut self,
        title: &str,
        detail: &str,
        severity: Severity,
        life: Option<Duration>,
    ) {
        let mut t = Toast::new(title, detail, severity);
        if let Some(life) = life {
            t.life = life;
        }
        // the level of the line is the severity of the box: a warning on screen is
        // a warning in the file, and the area says it was a toast
        crate::log::line(
            severity.level(),
            "toast",
            &format!(
                "{title}{}{detail}",
                if detail.is_empty() { "" } else { " — " }
            ),
        );
        // The same words again — on screen or already waiting — only raise the
        // count; anything else waits behind whatever is being read. A repeat must
        // not restart the clock, or a program that repeats itself pins the box to
        // the screen (`B8`).
        let seen = self
            .toast
            .iter_mut()
            .chain(self.toast_queue.iter_mut())
            .find(|t| t.same(title, detail));
        if let Some(seen) = seen {
            seen.times += 1;
            return;
        }
        self.toast_queue.push(t);
        self.next_toast();
    }

    /// Gives the screen to the next notice when it is free. Called on arrival and
    /// when the visible one leaves.
    fn next_toast(&mut self) {
        if self.toast.is_some() {
            return;
        }
        if let Some(t) = (!self.toast_queue.is_empty()).then(|| self.toast_queue.remove(0)) {
            self.toast = Some(t);
        }
    }

    /// Takes the notice out of the screen (the clock ran out or the owner
    /// clicked) and gives the turn to whatever was waiting.
    pub(crate) fn drop_toast(&mut self) -> bool {
        if self.toast.take().is_none() {
            return false;
        }
        self.next_toast();
        true
    }

    /// Drops the notice when its time on screen is over. The same turn handover
    /// as `drop_toast`, without treating a fresh notice as due.
    pub(crate) fn expire_toast(&mut self) -> bool {
        if !self.toast.as_ref().is_some_and(Toast::expired) {
            return false;
        }
        self.drop_toast()
    }

    /// Toast for the renderer, with the count when there was a repeat.
    pub(crate) fn toast_text(&self) -> Option<ToastText> {
        let t = self.toast.as_ref()?;
        if t.expired() {
            return None;
        }
        let detail = if t.detail.is_empty() {
            String::new()
        } else {
            t.detail.clone()
        };
        let title = if t.times > 1 {
            format!("{} (×{})", t.title, t.times)
        } else {
            t.title.clone()
        };
        Some(ToastText {
            title,
            detail,
            severity: t.severity,
        })
    }

    pub(crate) fn toast_queue_len(&self) -> usize {
        self.toast_queue.len()
    }

    pub(crate) fn toast_debug(&self) -> serde_json::Value {
        self.toast
            .as_ref()
            .filter(|t| !t.expired())
            .map_or(serde_json::Value::Null, |t| {
                serde_json::json!({
                    "title": t.title,
                    "detail": t.detail,
                    "severity": format!("{:?}", t.severity),
                    "times": t.times,
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A receipt, a warning and an error do not share the time on screen: the
    /// first is read in a glance, the others carry something to act on.
    #[test]
    fn an_error_stays_longer_than_a_receipt() {
        let ok = Toast::new("Opening", "https://x", Severity::Ok);
        let err = Toast::new("Link failed", "xdg-open: no method", Severity::Err);
        let warn = Toast::new("Security warning", "debug socket enabled", Severity::Warn);
        // a mode announcing itself has nothing to act on, so it is read like a
        // receipt: it stays as long as a glance takes
        let info = Toast::new("Copy mode", "", Severity::Info);
        assert_eq!(ok.life, TOAST_OK);
        assert_eq!(err.life, TOAST_LONG);
        assert_eq!(warn.life, TOAST_LONG);
        assert_eq!(info.life, TOAST_OK);
        assert!(ok.life < warn.life);
    }

    /// Two notices are the same only when both lines are: the title alone would
    /// merge "link refused" of two different links into one count.
    #[test]
    fn the_same_notice_needs_both_lines() {
        let t = Toast::new("Link refused", "http://a", Severity::Err);
        assert!(t.same("Link refused", "http://a"));
        assert!(!t.same("Link refused", "http://b"), "another link");
        assert!(!t.same("Link failed", "http://a"), "another title");
    }

    #[test]
    fn equal_notices_add_up_and_keep_the_clock() {
        let mut c = Chrome::new();
        c.toast("Saved", "a.conf", Severity::Ok);
        let since = c.toast.as_ref().expect("on screen").since;
        c.toast("Saved", "a.conf", Severity::Ok);
        let t = c.toast.as_ref().expect("still on screen");
        assert_eq!(t.times, 2, "the count is what grew");
        assert_eq!(t.since, since, "the clock is not restarted");
        assert_eq!(c.toast_queue_len(), 0);
    }

    #[test]
    fn the_queue_gives_the_screen_one_notice_at_a_time() {
        let mut c = Chrome::new();
        c.toast("A", "", Severity::Ok);
        c.toast("B", "", Severity::Ok);
        assert_eq!(
            c.toast.as_ref().map(|t| t.title.as_str()),
            Some("A"),
            "the first stays on screen"
        );
        assert_eq!(c.toast_queue_len(), 1, "the second waits");
        assert!(c.drop_toast());
        assert_eq!(
            c.toast.as_ref().map(|t| t.title.as_str()),
            Some("B"),
            "the next takes the screen"
        );
        assert_eq!(c.toast_queue_len(), 0);
    }

    #[test]
    fn an_expired_notice_leaves_on_expire_toast() {
        let mut c = Chrome::new();
        c.toast("A", "", Severity::Ok);
        c.toast("B", "", Severity::Ok);
        let t = c.toast.as_mut().expect("on screen");
        t.since = Instant::now()
            .checked_sub(t.life + Duration::from_secs(1))
            .expect("the clock goes back");
        assert!(c.expire_toast(), "the old notice leaves");
        assert_eq!(
            c.toast.as_ref().map(|t| t.title.as_str()),
            Some("B"),
            "the next takes the turn"
        );
        assert!(!c.expire_toast(), "a fresh notice is not expired");
    }
}
