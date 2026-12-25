//! Runs everything slow on its own thread, which owns the [`App`].

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use acidburn_core::{
    App, BookRef, CancelToken, CleanOptions, Ejected, Error, Length, Listing, Loaded, MusicListing,
    OtherFile, Position, Settings,
};

/// How often to look whether the headphones are connected.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// Of the whole progress, when the workout is also copied. Copying is the slow part.
const MAKING_SHARE: f64 = 0.35;

#[derive(Debug, Clone)]
pub enum Request {
    /// Makes the next workout, and puts it on the headphones or only in the output folder.
    Start {
        book: i64,
        length: Length,
        to_headphones: bool,
        /// Files that Acidburn did not put on the headphones, but can delete.
        approved: Vec<OtherFile>,
        cancel: CancelToken,
    },
    /// Puts the last workout on the headphones once more.
    LoadAgain {
        book: i64,
        approved: Vec<OtherFile>,
        cancel: CancelToken,
    },
    /// Puts shuffled songs on the headphones. Does not move the place in any book.
    SendMusic {
        /// Its path.
        playlist: String,
        length: Length,
        approved: Vec<OtherFile>,
        cancel: CancelToken,
    },
    SetPosition {
        book: i64,
        position: Position,
    },
    /// How much of the last workout was heard. Zero undoes it.
    Heard {
        book: i64,
        heard: Length,
    },
    Save {
        settings: Settings,
        /// Only if they were chosen just now.
        headphones: Option<PathBuf>,
    },
    FindHeadphones,
    Clean {
        dry_run: bool,
    },
    Refresh,
}

impl Request {
    /// The same again, but with these files deleted from the headphones.
    pub fn with_approved(mut self, files: Vec<OtherFile>) -> Self {
        if let Self::Start { approved, .. }
        | Self::LoadAgain { approved, .. }
        | Self::SendMusic { approved, .. } = &mut self
        {
            *approved = files;
        }
        self
    }
}

/// What everything looks like now.
#[derive(Debug)]
pub struct State {
    pub settings: Settings,
    /// Where they were last seen, if any were set up.
    pub headphones: Option<PathBuf>,
    pub connected: bool,
    pub listing: Result<Listing, String>,
    /// Nothing if no music folder was chosen.
    pub music: Option<Result<MusicListing, String>>,
}

#[derive(Debug)]
pub enum Event {
    Progress {
        what: String,
        /// From 0 to 1, if known.
        done: Option<f64>,
    },
    /// The request is finished, and closing the window does no harm.
    Done(Outcome),
    /// Follows each [`Self::Done`]. Then the next request can be made.
    State(Box<State>),
    Connected(bool),
    /// Nothing works, such as when the saved data cannot be opened.
    Broken(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Said(String),
    Failed(String),
    CanClean {
        files: usize,
        bytes: u64,
    },
    /// Nothing was changed, because these files on the headphones are not from Acidburn.
    /// The user has to approve that they are deleted.
    OtherFiles(Vec<OtherFile>),
    /// The settings.
    Saved,
    Nothing,
}

pub struct Worker {
    pub requests: Sender<Request>,
    pub events: Receiver<Event>,
}

impl Worker {
    /// `wake` is called after each event.
    pub fn start(data_dir: Option<PathBuf>, wake: impl Fn() + Send + 'static) -> Self {
        let (requests, received) = mpsc::channel();
        let (sender, events) = mpsc::channel();
        std::thread::spawn(move || {
            let send = |event| {
                // Fails when the window is gone, which ends the loop below too.
                let _ = sender.send(event);
                wake();
            };
            match App::open(data_dir) {
                Ok(app) => work(app, &received, &send),
                Err(e) => send(Event::Broken(explain(&e))),
            }
        });
        Self { requests, events }
    }
}

fn work(mut app: App, requests: &Receiver<Request>, send: &impl Fn(Event)) {
    let mut request = Request::Refresh;
    loop {
        let outcome = run(&mut app, request, send);
        send(Event::Done(outcome));
        let mut connected = match state(&mut app, send) {
            Ok(state) => {
                let connected = state.connected;
                send(Event::State(Box::new(state)));
                connected
            }
            Err(e) => return send(Event::Broken(explain(&e))),
        };
        request = loop {
            match requests.recv_timeout(LOOK_EVERY) {
                Ok(request) => break request,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let now = app.headphones_in_place().unwrap_or(connected);
                    if now != connected {
                        connected = now;
                        send(Event::Connected(now));
                    }
                }
            }
        };
    }
}

fn state(app: &mut App, send: &impl Fn(Event)) -> Result<State, Error> {
    let settings = app.settings()?;
    let listing = match &settings.library_dir {
        Some(_) => app.list(measuring(send)).map_err(|e| explain(&e)),
        None => Ok(Listing::default()),
    };
    let music = settings
        .music_dir
        .is_some()
        .then(|| app.playlists().map_err(|e| explain(&e)));
    Ok(State {
        settings,
        headphones: app.headphones()?.map(|headphones| headphones.folder),
        connected: app.headphones_in_place()?,
        listing,
        music,
    })
}

fn measuring(send: &impl Fn(Event)) -> impl FnMut(&str) {
    move |title| {
        send(Event::Progress {
            what: format!("Measuring {title}"),
            done: None,
        });
    }
}

fn run(app: &mut App, request: Request, send: &impl Fn(Event)) -> Outcome {
    // Asked before anything is made. Loading checks it again.
    if let Request::Start {
        to_headphones: true,
        approved,
        ..
    }
    | Request::LoadAgain { approved, .. }
    | Request::SendMusic { approved, .. } = &request
    {
        match app.other_files() {
            Ok(files) if files.iter().all(|file| approved.contains(file)) => {}
            Ok(files) => return Outcome::OtherFiles(files),
            Err(e) => return Outcome::Failed(explain(&e)),
        }
    }
    let result = match request {
        Request::Start {
            book,
            length,
            to_headphones: true,
            approved,
            cancel,
        } => send_next(app, book, length, &approved, &cancel, send),
        Request::Start {
            book,
            length,
            to_headphones: false,
            cancel,
            ..
        } => make_next(app, book, length, &cancel, send),
        Request::LoadAgain {
            book,
            approved,
            cancel,
        } => load(app, book, 0.0, &approved, &cancel, send)
            .map(|ending| format!("Ready. {ending}"))
            .map_err(|e| not_loaded(&e)),
        Request::SendMusic {
            playlist,
            length,
            approved,
            cancel,
        } => {
            send_music(app, &playlist, length, &approved, &cancel, send).map_err(|e| not_loaded(&e))
        }
        Request::SetPosition { book, position } => app
            .set_position(BookRef::Id(book), position, measuring(send))
            .map(|status| format!("Your place is now {}.", status.position))
            .map_err(|e| explain(&e)),
        Request::Heard { book, heard } => {
            let book = BookRef::Id(book);
            let position = if heard == Length::ZERO {
                app.undo(book).map(|(_, chunk)| chunk.previous_position)
            } else {
                app.listened(book, heard).map(|(_, position)| position)
            };
            position
                .map(|position| format!("Your place is now {position}."))
                .map_err(|e| explain(&e))
        }
        Request::Save {
            settings,
            headphones,
        } => match save(app, settings, headphones) {
            Ok(()) => return Outcome::Saved,
            Err(e) => Err(explain(&e)),
        },
        Request::FindHeadphones => match app.find_headphones() {
            Ok(_) => return Outcome::Nothing,
            Err(e) => Err(explain(&e)),
        },
        Request::Clean { dry_run } => return clean(app, dry_run),
        Request::Refresh => return Outcome::Nothing,
    };
    match result {
        Ok(text) => Outcome::Said(text),
        Err(text) => Outcome::Failed(text),
    }
}

/// Makes the next workout without putting it anywhere else.
fn make_next(
    app: &mut App,
    book: i64,
    length: Length,
    cancel: &CancelToken,
    send: &impl Fn(Event),
) -> Result<String, String> {
    let (folder, is_end) = export(app, book, length, 1.0, cancel, send).map_err(|e| match e {
        Error::Cancelled => "Cancelled. Your place has not moved.".to_owned(),
        e => explain(&e),
    })?;
    let ready = match folder {
        Some(folder) => format!("Ready, in {}.", folder.display()),
        None => "Ready.".into(),
    };
    Ok(ready + end_note(is_end))
}

/// Makes the next workout and puts it on the headphones. If it does not get there, the place
/// in the book goes back, or the next workout would skip what was never heard.
fn send_next(
    app: &mut App,
    book: i64,
    length: Length,
    approved: &[OtherFile],
    cancel: &CancelToken,
    send: &impl Fn(Event),
) -> Result<String, String> {
    let (_, is_end) =
        export(app, book, length, MAKING_SHARE, cancel, send).map_err(|e| match e {
            Error::Cancelled => "Cancelled. Nothing changed.".to_owned(),
            e => explain(&e),
        })?;
    let error = match load(app, book, MAKING_SHARE, approved, cancel, send) {
        Ok(ending) => return Ok(format!("Ready. {ending}{}", end_note(is_end))),
        Err(e) => e,
    };
    let problem = not_loaded(&error);
    Err(match app.undo(BookRef::Id(book)) {
        Ok((_, chunk)) => format!(
            "{problem} Your place in the book is still {}.",
            chunk.previous_position
        ),
        Err(e) => format!(
            "{problem} Your place in the book has moved anyway, so check it before you go on: {}",
            explain(&e)
        ),
    })
}

fn not_loaded(error: &Error) -> String {
    match error {
        Error::Cancelled => "Cancelled. There may be no workout on the headphones now.".into(),
        e => explain(e),
    }
}

fn send_music(
    app: &mut App,
    playlist: &str,
    length: Length,
    approved: &[OtherFile],
    cancel: &CancelToken,
    send: &impl Fn(Event),
) -> Result<String, Error> {
    let music = app.load_music(playlist, length, approved, cancel, |done| {
        send(Event::Progress {
            what: "Sending the music".into(),
            done: Some(done),
        });
    })?;
    let count = music.loaded.files.len();
    let mut text = format!(
        "Ready. {} {}, {}.",
        eject(app, &music.loaded),
        songs_of(count),
        music.length
    );
    if music.is_short {
        text += " That is the whole playlist, so it ends before your workout does.";
    }
    match music.skipped.len() {
        0 => {}
        skipped => text += &format!(" Left out {} that cannot be read.", songs_of(skipped)),
    }
    Ok(text)
}

/// Returns the folder it is in, if known, and whether it is the end of the book.
fn export(
    app: &mut App,
    book: i64,
    length: Length,
    share: f64,
    cancel: &CancelToken,
    send: &impl Fn(Event),
) -> Result<(Option<PathBuf>, bool), Error> {
    let settings = app.settings()?;
    let exported = app.export_next(
        BookRef::Id(book),
        Some(length),
        &settings.export,
        cancel,
        measuring(send),
        |done| {
            send(Event::Progress {
                what: "Making the next part".into(),
                done: Some(done * share),
            });
        },
    )?;
    let first = exported.chunk.files.first();
    let folder = first.and_then(|file| file.parent()).map(PathBuf::from);
    Ok((folder, exported.is_end_of_book()))
}

/// Returns what the user has to know about unplugging the headphones.
fn load(
    app: &mut App,
    book: i64,
    from: f64,
    approved: &[OtherFile],
    cancel: &CancelToken,
    send: &impl Fn(Event),
) -> Result<String, Error> {
    let copying = |done: f64| {
        send(Event::Progress {
            what: "Copying to the headphones".into(),
            done: Some(from + done * (1.0 - from)),
        });
    };
    let loaded = match app.load(BookRef::Id(book), approved, cancel, copying) {
        Ok(loaded) => loaded,
        // The output folder is on them, so it is where it should be.
        Err(Error::AlreadyOnHeadphones) => return Ok(EJECT.into()),
        Err(e) => return Err(e),
    };
    Ok(eject(app, &loaded))
}

const EJECT: &str = "Eject the headphones before you unplug them.";

/// Returns what the user has to know about unplugging the headphones.
fn eject(app: &App, loaded: &Loaded) -> String {
    match app.eject(loaded) {
        Ejected::Yes => "You can unplug the headphones now.".into(),
        Ejected::Unsupported => EJECT.into(),
        Ejected::Failed(reason) => format!("{EJECT} It did not work from here: {reason}"),
    }
}

fn end_note(is_end: bool) -> &'static str {
    if is_end {
        " This is the end of the book."
    } else {
        ""
    }
}

fn save(app: &mut App, settings: Settings, headphones: Option<PathBuf>) -> Result<(), Error> {
    app.save_settings(settings)?;
    if let Some(folder) = headphones {
        app.set_headphones(Some(&folder))?;
    }
    Ok(())
}

fn clean(app: &mut App, dry_run: bool) -> Outcome {
    let options = CleanOptions {
        include_last: false,
        dry_run,
    };
    let cleaned = match app.clean(None, options) {
        Ok(cleaned) => cleaned,
        Err(e) => return Outcome::Failed(explain(&e)),
    };
    let (files, bytes) = (cleaned.files.len(), cleaned.total_bytes());
    if dry_run && files > 0 {
        return Outcome::CanClean { files, bytes };
    }
    let mut text = match files {
        0 => "There are no old workouts to delete.".to_owned(),
        _ => format!("Deleted {}.", files_of(files, bytes)),
    };
    if cleaned.failed.is_empty() {
        return Outcome::Said(text);
    }
    if files == 0 {
        text.clear();
    }
    for problem in &cleaned.failed {
        text += " ";
        text += &explain(problem);
    }
    Outcome::Failed(text.trim_start().to_owned())
}

/// `3 files (86 MB)`
pub fn files_of(files: usize, bytes: u64) -> String {
    let word = if files == 1 { "file" } else { "files" };
    format!("{files} {word} ({} MB)", bytes.div_ceil(1_000_000))
}

pub fn songs_of(count: usize) -> String {
    format!("{count} {}", if count == 1 { "song" } else { "songs" })
}

/// An error as sentences, with what to do about it in this window.
fn explain(error: &Error) -> String {
    let advice = match error {
        Error::NotConfigured(_) => "Choose it in Settings.",
        Error::BookMissing(_) => "Put it back, or choose another book.",
        Error::Finished(_) => "Choose another book, or change your place in this one.",
        Error::FilesChanged { .. } => "Check your place first.",
        Error::PlaylistMissing => "Choose another one.",
        Error::NoHeadphones => "Choose them in Settings.",
        Error::HeadphonesNotFound => "If you formatted them, choose them again in Settings.",
        Error::ExportGone(_) => {
            "To make this workout again, click \"Didn't finish it?\" and choose 0 minutes."
        }
        Error::FfmpegMissing { .. } | Error::NoMp3Encoder => "Then start Acidburn again.",
        _ => "",
    };
    let text = error.to_string();
    let mut chars = text.chars();
    let mut text: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    };
    if !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
    if !advice.is_empty() {
        text.push(' ');
        text += advice;
    }
    text
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    const HALF_MINUTE: Length = Length::from_secs(30);

    struct Setup {
        dir: tempfile::TempDir,
        app: App,
        book: i64,
    }

    impl Setup {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut app = App::open(Some(dir.path().join("data"))).unwrap();
            let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/librivox");
            app.save_settings(Settings {
                library_dir: Some(library),
                output_dir: Some(dir.path().join("out")),
                ..Settings::default()
            })
            .unwrap();
            let headphones = dir.path().join("headphones");
            std::fs::create_dir(&headphones).unwrap();
            app.set_headphones(Some(&headphones)).unwrap();
            let listing = app.list(|_| ()).unwrap();
            let book = listing.books.iter().find(|book| book.files.len() > 1);
            let book = book.unwrap().id;
            Self { dir, app, book }
        }

        fn start(&mut self, cancel: &CancelToken, send: impl Fn(Event)) -> Outcome {
            let request = Request::Start {
                book: self.book,
                length: HALF_MINUTE,
                to_headphones: true,
                approved: Vec::new(),
                cancel: cancel.clone(),
            };
            run(&mut self.app, request, &send)
        }

        fn position(&mut self) -> Position {
            let listing = self.app.list(|_| ()).unwrap();
            let book = listing.books.iter().find(|book| book.id == self.book);
            book.unwrap().position
        }

        fn on_headphones(&self) -> Vec<PathBuf> {
            std::fs::read_dir(self.dir.path().join("headphones"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "mp3"))
                .collect()
        }
    }

    #[test]
    fn the_place_moves_only_if_the_workout_gets_to_the_headphones() {
        let mut setup = Setup::new();
        let outcome = setup.start(&CancelToken::new(), |_| ());
        assert!(matches!(outcome, Outcome::Said(_)), "{outcome:?}");
        let place = setup.position();
        assert!(place > Position::START);
        assert_eq!(setup.on_headphones().len(), 1);

        // Cancelled while copying, when the export is already recorded.
        let cancel = CancelToken::new();
        let outcome = setup.start(&cancel, |event| {
            if matches!(event, Event::Progress { what, .. } if what.starts_with("Copying")) {
                cancel.cancel();
            }
        });
        let Outcome::Failed(text) = outcome else {
            panic!("it was cancelled");
        };
        assert!(text.contains(&place.to_string()), "{text}");
        assert_eq!(setup.position(), place);
        assert!(setup.on_headphones().is_empty());

        // Not plugged in.
        let folder = setup.dir.path().join("headphones");
        std::fs::rename(&folder, setup.dir.path().join("away")).unwrap();
        let outcome = setup.start(&CancelToken::new(), |event| {
            assert!(!matches!(event, Event::Progress { .. }), "nothing to make");
        });
        assert!(matches!(outcome, Outcome::Failed(_)));
        assert_eq!(setup.position(), place);
    }

    #[test]
    fn hearing_none_of_a_workout_undoes_it() {
        let mut setup = Setup::new();
        setup.start(&CancelToken::new(), |_| ());
        let book = setup.book;
        let heard = |heard| Request::Heard { book, heard };
        run(&mut setup.app, heard(Length::from_secs(10)), &|_| ());
        assert_eq!(setup.position(), Position::from_ms(10_000));
        run(&mut setup.app, heard(Length::ZERO), &|_| ());
        assert_eq!(setup.position(), Position::START);
        let listing = setup.app.list(|_| ()).unwrap();
        assert!(listing.books.iter().all(|book| book.last_chunk.is_none()));
    }

    #[test]
    fn errors_read_as_sentences_with_advice() {
        assert_eq!(
            explain(&Error::NotConfigured("library")),
            "No library folder is set. Choose it in Settings."
        );
        assert_eq!(files_of(1, 1), "1 file (1 MB)");
    }
}
