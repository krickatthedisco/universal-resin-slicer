//! A copy of the plate kept while Amber runs, so a crash or a closed window
//! does not lose the work.
//!
//! Each window writes its own copy into the `recovery` folder beside
//! Amber's settings, and holds a lock beside the copy while it runs. A copy
//! whose lock nobody holds was left by a window that has gone: the next
//! window to start claims the newest such copy and offers it back.

use crate::cli::plural;
use crate::plate::{self, PlateData, Summary};
use anyhow::Result;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Quiet time after the last change before the copy is written.
const SETTLE: Duration = Duration::from_secs(2);
/// A plate that never stops changing is still written this often.
const AT_MOST: Duration = Duration::from_secs(30);
/// Copies nobody restores are removed once they are this old.
const KEEP: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// A copy left by a window that has gone.
pub struct Offer {
    id: String,
    /// Held so a second window does not offer the same copy.
    lock: File,
    pub summary: Summary,
    pub when: SystemTime,
}

impl Offer {
    /// "boat.amber · 3DBenchy and 1 more · 139 supports · 12 min ago"
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(name) = self
            .summary
            .from
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
        {
            parts.push(name.to_string());
        }
        parts.push(models(&self.summary.names));
        if self.summary.supports > 0 {
            parts.push(plural(self.summary.supports, "support", "supports"));
        }
        parts.push(ago(self.when, SystemTime::now()));
        parts.join(" · ")
    }
}

/// What the window should do about its copy this frame.
#[derive(Debug, PartialEq)]
pub enum Due {
    Nothing,
    /// Look again after this long.
    Later(Duration),
    /// Write the plate as it is now, at this change count.
    Write(u64),
    /// Nothing is left worth keeping: remove the copy.
    Remove,
}

pub struct Recovery {
    /// The recovery folder. `None` when Amber has no settings folder.
    dir: Option<PathBuf>,
    /// This window's name for its copy and lock.
    id: String,
    /// This window's lock, taken with its first copy.
    lock: Option<File>,
    /// The change count the copy on disk holds, or `None` for no copy.
    on_disk: Option<u64>,
    /// A change not yet written: its count, when the first unwritten change
    /// was seen and when the plate last changed.
    waiting: Option<(u64, Instant, Instant)>,
    writer: Option<JoinHandle<Result<()>>>,
    pub offer: Option<Offer>,
}

impl Recovery {
    /// Uses the folder beside Amber's settings, and claims a copy a closed
    /// window left there.
    pub fn start() -> Self {
        Self::in_folder(eframe::storage_dir("Amber").map(|dir| dir.join("recovery")))
    }

    pub fn in_folder(dir: Option<PathBuf>) -> Self {
        let offer = dir.as_deref().and_then(claim);
        Self {
            dir,
            id: format!("{}-{}", stamp(), std::process::id()),
            lock: None,
            on_disk: None,
            waiting: None,
            writer: None,
            offer,
        }
    }

    /// Where the offered copy is, to read it.
    pub fn offered_copy(&self) -> Option<PathBuf> {
        let offer = self.offer.as_ref()?;
        Some(self.dir.as_ref()?.join(format!("{}.amber", offer.id)))
    }

    /// True when the copy on disk already holds the plate at this count.
    pub fn holds(&self, generation: u64) -> bool {
        self.on_disk == Some(generation)
    }

    /// What to do this frame. `wanted` is the plate's change count, or
    /// `None` when nothing is worth keeping: an empty plate, or one saved
    /// and unchanged since.
    pub fn due(&mut self, wanted: Option<u64>, now: Instant) -> Due {
        if self.dir.is_none() {
            return Due::Nothing;
        }
        if let Some(writer) = &self.writer {
            if !writer.is_finished() {
                return Due::Later(Duration::from_millis(200));
            }
            self.join();
        }
        let Some(generation) = wanted else {
            self.waiting = None;
            return if self.on_disk.is_some() {
                Due::Remove
            } else {
                Due::Nothing
            };
        };
        if self.on_disk == Some(generation) {
            self.waiting = None;
            return Due::Nothing;
        }
        let (first, last) = match self.waiting {
            Some((seen, first, last)) if seen == generation => (first, last),
            Some((_, first, _)) => (first, now),
            None => (now, now),
        };
        self.waiting = Some((generation, first, last));
        let wait = SETTLE
            .saturating_sub(now.saturating_duration_since(last))
            .min(AT_MOST.saturating_sub(now.saturating_duration_since(first)));
        if wait.is_zero() {
            Due::Write(generation)
        } else {
            Due::Later(wait)
        }
    }

    /// Writes the plate on its own thread.
    pub fn write(&mut self, generation: u64, plate: PlateData, from: Option<PathBuf>) {
        self.join();
        let Some(path) = self.own_copy() else {
            return;
        };
        self.on_disk = Some(generation);
        self.waiting = None;
        self.writer = Some(std::thread::spawn(move || {
            plate::write_copy(&path, &plate, from.as_deref())
        }));
    }

    pub fn remove(&mut self) {
        self.join();
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_file(dir.join(format!("{}.amber", self.id)));
        }
        self.on_disk = None;
        self.waiting = None;
    }

    /// Deletes the offered copy.
    pub fn discard(&mut self) {
        if let (Some(offer), Some(dir)) = (self.offer.take(), &self.dir) {
            remove(dir, &offer.id, offer.lock);
        }
    }

    /// Makes the offered copy this window's own, once the plate it holds
    /// is on the bed at this change count.
    pub fn adopt(&mut self, generation: u64) {
        let Some(offer) = self.offer.take() else {
            return;
        };
        self.join();
        let (Some(dir), Some(own)) = (self.dir.clone(), self.own_copy()) else {
            return;
        };
        let copy = dir.join(format!("{}.amber", offer.id));
        if std::fs::rename(&copy, &own).is_ok() {
            self.on_disk = Some(generation);
            self.waiting = None;
        } else {
            // Written again from the plate on the next pass.
            self.on_disk = None;
        }
        remove(&dir, &offer.id, offer.lock);
    }

    /// Brings the copy up to date as the window closes and lets go of the
    /// locks. A copy that is kept is offered at the next start. `plate` is
    /// the plate to write, when the copy does not hold it yet.
    pub fn finish(&mut self, wanted: Option<u64>, plate: Option<(PlateData, Option<PathBuf>)>) {
        self.join();
        match (wanted, plate) {
            (None, _) => self.remove(),
            (Some(generation), Some((data, from))) if !self.holds(generation) => {
                if let Some(path) = self.own_copy() {
                    match plate::write_copy(&path, &data, from.as_deref()) {
                        Ok(()) => self.on_disk = Some(generation),
                        Err(err) => eprintln!("Could not keep a copy of the plate: {err:#}"),
                    }
                }
            }
            _ => {}
        }
        // The offered copy stays for the next start, and so does this
        // window's, once its lock is let go.
        self.offer = None;
        if self.lock.take().is_some()
            && self.on_disk.is_none()
            && let Some(dir) = &self.dir
        {
            let _ = std::fs::remove_file(dir.join(format!("{}.lock", self.id)));
        }
    }

    /// This window's copy, taking the lock beside it first.
    fn own_copy(&mut self) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        if self.lock.is_none() {
            std::fs::create_dir_all(dir).ok()?;
            let lock = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join(format!("{}.lock", self.id)))
                .ok()?;
            // The name is this window's own, so nobody else holds it.
            let _ = lock.try_lock();
            self.lock = Some(lock);
        }
        Some(dir.join(format!("{}.amber", self.id)))
    }

    fn join(&mut self) {
        if let Some(writer) = self.writer.take() {
            match writer.join() {
                Ok(Ok(())) => {}
                Ok(Err(err)) => eprintln!("Could not keep a copy of the plate: {err:#}"),
                Err(_) => eprintln!("Could not keep a copy of the plate."),
            }
        }
    }
}

/// Claims the newest copy no running window holds, and removes copies
/// nobody has restored in two weeks.
fn claim(dir: &Path) -> Option<Offer> {
    let mut ids: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let (id, _) = name.split_once('.')?;
            is_id(id).then(|| id.to_string())
        })
        .collect();
    ids.sort();
    ids.dedup();
    let mut left = Vec::new();
    for id in ids {
        let Ok(lock) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{id}.lock")))
        else {
            continue;
        };
        if lock.try_lock().is_err() {
            // A running window's.
            continue;
        }
        let _ = std::fs::remove_file(dir.join(format!("{id}.amber.part")));
        match std::fs::metadata(dir.join(format!("{id}.amber"))).and_then(|m| m.modified()) {
            Ok(when) => left.push((when, id, lock)),
            Err(_) => remove(dir, &id, lock),
        }
    }
    left.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let now = SystemTime::now();
    let mut offer = None;
    for (when, id, lock) in left {
        if offer.is_none()
            && let Ok(summary) = plate::summary(&dir.join(format!("{id}.amber")))
        {
            offer = Some(Offer {
                id,
                lock,
                summary,
                when,
            });
        } else if now.duration_since(when).is_ok_and(|age| age > KEEP) {
            remove(dir, &id, lock);
        }
    }
    offer
}

fn remove(dir: &Path, id: &str, lock: File) {
    let _ = std::fs::remove_file(dir.join(format!("{id}.amber")));
    drop(lock);
    let _ = std::fs::remove_file(dir.join(format!("{id}.lock")));
}

/// Copies are named by the time their window started and its process.
/// Milliseconds since 1970, never the same twice in one run, so two
/// windows' copies in one process (the tests make several) keep apart.
fn stamp() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    // Renamed try_update in newer Rust, past the oldest Amber builds with.
    #[allow(deprecated)]
    let before = LAST
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(now.max(last + 1))
        })
        .unwrap_or(now);
    now.max(before + 1)
}

fn is_id(id: &str) -> bool {
    id.split_once('-').is_some_and(|(stamp, process)| {
        !stamp.is_empty()
            && !process.is_empty()
            && stamp.bytes().all(|b| b.is_ascii_digit())
            && process.bytes().all(|b| b.is_ascii_digit())
    })
}

pub(super) fn models(names: &[String]) -> String {
    match names {
        [] => "No models".into(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, rest @ ..] => format!("{one} and {} more", rest.len()),
    }
}

fn ago(when: SystemTime, now: SystemTime) -> String {
    let minutes = now.duration_since(when).map_or(0, |age| age.as_secs() / 60);
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..1440 => format!("{} h ago", minutes / 60),
        1440..2880 => "yesterday".into(),
        _ => format!("{} days ago", minutes / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::box_mesh;
    use crate::printer::PrintSettings;
    use crate::scene::Document;

    fn plate(names: &[&str]) -> PlateData {
        let mut doc = Document::new();
        for name in names {
            doc.add_mesh(
                (*name).into(),
                box_mesh([0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            );
        }
        PlateData {
            machine_id: "anycubic-photon-m3-max".into(),
            rotate_180: false,
            mirror_x: false,
            mirror_y: false,
            settings: PrintSettings::default(),
            objects: doc.objects.clone(),
            supports: Vec::new(),
            drains: Vec::new(),
            ..Default::default()
        }
    }

    fn folder(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("amber-recovery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_copy_is_written_once_the_plate_settles() {
        let mut recovery = Recovery::in_folder(Some(folder("settle")));
        let start = Instant::now();
        assert_eq!(recovery.due(None, start), Due::Nothing);
        assert_eq!(
            recovery.due(Some(3), start),
            Due::Later(Duration::from_secs(2))
        );
        // Each change starts the quiet time again.
        let later = start + Duration::from_secs(1);
        assert_eq!(
            recovery.due(Some(4), later),
            Due::Later(Duration::from_secs(2))
        );
        assert_eq!(
            recovery.due(Some(4), later + Duration::from_secs(2)),
            Due::Write(4)
        );
        // A plate that never settles is still written now and then.
        let mut busy = Recovery::in_folder(Some(folder("busy")));
        let mut now = start;
        let mut count = 10;
        while busy.due(Some(count), now) != Due::Write(count) {
            now += Duration::from_secs(1);
            count += 1;
            assert!(now - start <= AT_MOST, "never written");
        }
    }

    #[test]
    fn a_closed_window_leaves_its_plate_for_the_next() {
        let dir = folder("closed");
        let mut first = Recovery::in_folder(Some(dir.clone()));
        assert!(first.offer.is_none());
        first.write(
            5,
            plate(&["boat", "cube", "ring"]),
            Some(dir.join("boat.amber")),
        );
        // While the first window runs, its copy is its own.
        assert!(Recovery::in_folder(Some(dir.clone())).offer.is_none());
        first.finish(Some(5), None);
        drop(first);

        let mut second = Recovery::in_folder(Some(dir.clone()));
        let offer = second.offer.as_ref().expect("the plate is offered");
        assert_eq!(offer.summary.names, ["boat", "cube", "ring"]);
        assert_eq!(offer.describe(), "boat.amber · boat and 2 more · just now");
        // Only one window offers it.
        assert!(Recovery::in_folder(Some(dir.clone())).offer.is_none());
        let copy = second.offered_copy().unwrap();
        assert_eq!(plate::read_plate(&copy).unwrap().objects.len(), 3);
        second.adopt(9);
        assert!(second.holds(9));
        assert!(second.offer.is_none());
        // The restored plate is now the second window's copy, kept on close.
        second.finish(Some(9), None);
        drop(second);
        let mut third = Recovery::in_folder(Some(dir.clone()));
        assert!(third.offer.is_some());
        third.discard();
        third.finish(None, None);
        drop(third);
        assert!(Recovery::in_folder(Some(dir.clone())).offer.is_none());
        let left = std::fs::read_dir(&dir).unwrap().count();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, 0, "nothing is left behind");
    }

    #[test]
    fn an_empty_or_saved_plate_keeps_no_copy() {
        let dir = folder("empty");
        let mut recovery = Recovery::in_folder(Some(dir.clone()));
        recovery.write(2, plate(&["cube"]), None);
        recovery.join();
        assert_eq!(recovery.due(Some(2), Instant::now()), Due::Nothing);
        assert_eq!(recovery.due(None, Instant::now()), Due::Remove);
        recovery.remove();
        recovery.finish(None, None);
        let left = std::fs::read_dir(&dir).unwrap().count();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, 0);
    }

    #[test]
    fn times_read_as_words() {
        let now = UNIX_EPOCH + Duration::from_secs(10_000_000);
        let before = |minutes: u64| now - Duration::from_secs(minutes * 60);
        assert_eq!(ago(before(0), now), "just now");
        assert_eq!(ago(before(12), now), "12 min ago");
        assert_eq!(ago(before(150), now), "2 h ago");
        assert_eq!(ago(before(1500), now), "yesterday");
        assert_eq!(ago(before(4400), now), "3 days ago");
        assert_eq!(ago(now + Duration::from_secs(60), now), "just now");
        assert_eq!(models(&["a".into(), "b".into()]), "a and b");
        assert!(is_id("1765400000000-4242"));
        assert!(!is_id("notes"));
        assert!(!is_id("12-"));
    }
}
