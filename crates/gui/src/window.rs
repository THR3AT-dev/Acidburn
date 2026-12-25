//! What the window shows, and what clicking does.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use acidburn_core::{
    BookStatus, CancelToken, Chunk, Ending, Length, OtherFile, Playlist, Position, Settings, Speed,
};
use eframe::egui::{
    self, Align, Button, CentralPanel, DragValue, Frame, Layout, Margin, Panel, RichText,
    ScrollArea, Slider, TextEdit, Ui,
};

use crate::style::{
    self, BOOK, BOOK_PANEL, DIM, GO, MUSIC, MUSIC_PANEL, WARNING, bar, dim, go, link, small,
};
use crate::worker::{Event, Outcome, Request, State, Worker, files_of, songs_of};

const MINUTE_MS: u64 = 60_000;
/// Of what is shown. The rest of a larger window stays empty.
const MAX_SIZE: egui::Vec2 = egui::vec2(460.0, 680.0);

pub struct Window {
    worker: Worker,
    /// Nothing until the books were listed once.
    state: Option<State>,
    /// Set while the worker is busy. Nothing else can be started then.
    busy: Option<Busy>,
    broken: Option<String>,
    message: Option<Message>,
    screen: Screen,
    kind: Kind,
    /// The ID and title of the chosen book.
    book: Option<(i64, String)>,
    /// The path of the chosen playlist.
    playlist: Option<String>,
    minutes: u32,
    /// The text of the place being edited.
    place: Option<String>,
    /// How many minutes of the last workout were heard, while asking.
    heard: Option<u64>,
    /// The number of old files and their size, while asking.
    can_clean: Option<(usize, u64)>,
    /// The last thing that was started.
    last: Option<Request>,
    /// Files on the headphones that have to go first, while asking.
    others: Option<Vec<OtherFile>>,
    picking: Option<Receiver<(Folder, Option<PathBuf>)>>,
}

/// What the workout is. It is never both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Book,
    Music,
}

struct Busy {
    what: String,
    done: Option<f64>,
    /// If it can be cancelled.
    cancel: Option<CancelToken>,
}

struct Message {
    text: String,
    is_problem: bool,
}

enum Screen {
    Workout,
    Books,
    Settings(Box<Draft>),
}

/// Settings that were not saved yet.
struct Draft {
    settings: Settings,
    /// If they were chosen just now.
    headphones: Option<PathBuf>,
}

#[derive(Clone, Copy)]
enum Folder {
    Library,
    Output,
    Music,
    Headphones,
}

impl Window {
    pub fn new(ctx: &egui::Context, worker: Worker) -> Self {
        style::apply(ctx);
        Self {
            worker,
            state: None,
            // The worker starts by listing the books.
            busy: Some(Busy {
                what: "Looking for your books".into(),
                done: None,
                cancel: None,
            }),
            broken: None,
            message: None,
            screen: Screen::Workout,
            kind: Kind::Book,
            book: None,
            playlist: None,
            minutes: 60,
            place: None,
            heard: None,
            can_clean: None,
            last: None,
            others: None,
            picking: None,
        }
    }

    fn receive(&mut self) {
        loop {
            match self.worker.events.try_recv() {
                Ok(event) => self.handle(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.broken.is_none() {
                        self.broken =
                            Some("Something went wrong inside Acidburn. Start it again.".into());
                    }
                    break;
                }
            }
        }
        let picked = self.picking.as_ref().map(Receiver::try_recv);
        match picked {
            Some(Ok((folder, path))) => {
                self.picking = None;
                if let (Some(path), Screen::Settings(draft)) = (path, &mut self.screen) {
                    match folder {
                        Folder::Library => draft.settings.library_dir = Some(path),
                        Folder::Output => draft.settings.output_dir = Some(path),
                        Folder::Music => draft.settings.music_dir = Some(path),
                        Folder::Headphones => draft.headphones = Some(path),
                    }
                }
            }
            Some(Err(TryRecvError::Disconnected)) => self.picking = None,
            _ => {}
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Progress { what, done } => {
                if let Some(busy) = &mut self.busy {
                    busy.what = what;
                    busy.done = done;
                }
            }
            Event::Done(outcome) => {
                if let Some(busy) = &mut self.busy {
                    busy.cancel = None;
                }
                self.message = match outcome {
                    Outcome::Nothing => None,
                    Outcome::Saved => {
                        self.screen = Screen::Workout;
                        None
                    }
                    Outcome::CanClean { files, bytes } => {
                        self.can_clean = Some((files, bytes));
                        None
                    }
                    Outcome::OtherFiles(files) => {
                        self.others = Some(files);
                        None
                    }
                    Outcome::Failed(text) => Some(Message {
                        text,
                        is_problem: true,
                    }),
                    Outcome::Said(text) => {
                        self.place = None;
                        self.heard = None;
                        Some(Message {
                            text,
                            is_problem: false,
                        })
                    }
                };
            }
            Event::State(state) => self.show_state(*state),
            Event::Connected(connected) => {
                if let Some(state) = &mut self.state {
                    state.connected = connected;
                }
            }
            Event::Broken(text) => self.broken = Some(text),
        }
    }

    fn show_state(&mut self, state: State) {
        self.busy = None;
        let usual = |state: &State| state.settings.workout_length;
        if self
            .state
            .as_ref()
            .is_none_or(|old| usual(old) != usual(&state))
        {
            self.minutes = usual(&state)
                .map_or(60, minutes)
                .clamp(*style::MINUTES.start(), *style::MINUTES.end());
        }
        if let Ok(listing) = &state.listing {
            let books = &listing.books;
            // IDs can be used again, so the title has to fit too. A moved book has a new ID.
            let chosen = self.book.as_ref().and_then(|(id, title)| {
                books
                    .iter()
                    .find(|book| book.id == *id && book.title == *title)
                    .or_else(|| books.iter().find(|book| book.title == *title))
            });
            let current = || books.iter().find(|book| book.is_current);
            self.book = chosen
                .or_else(current)
                .or(books.first())
                .map(|book| (book.id, book.title.clone()));
        }
        if let Some(Ok(music)) = &state.music {
            let playlists = &music.playlists;
            if !playlists
                .iter()
                .any(|p| Some(&p.path) == self.playlist.as_ref())
            {
                self.playlist = playlists.first().map(|playlist| playlist.path.clone());
            }
        }
        let settings = &state.settings;
        let is_new = settings.library_dir.is_none() || settings.output_dir.is_none();
        if is_new && !matches!(self.screen, Screen::Settings(_)) {
            self.screen = Screen::Settings(Box::new(first_draft(settings.clone())));
        }
        self.state = Some(state);
    }

    fn ask(&mut self, request: Request, what: &str) {
        let cancel = match &request {
            Request::Start { cancel, .. }
            | Request::LoadAgain { cancel, .. }
            | Request::SendMusic { cancel, .. } => Some(cancel.clone()),
            _ => None,
        };
        self.message = None;
        self.can_clean = None;
        self.others = None;
        self.last = Some(request.clone());
        self.busy = Some(Busy {
            what: what.into(),
            done: cancel.is_some().then_some(0.0),
            cancel,
        });
        // If the worker is gone, `receive` notices.
        let _ = self.worker.requests.send(request);
    }

    fn pick(&mut self, folder: Folder, title: &str, start: Option<&Path>, frame: &eframe::Frame) {
        let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
        if frame.winit_window().is_some() {
            dialog = dialog.set_parent(frame);
        }
        if let Some(start) = start.filter(|start| start.is_dir()) {
            dialog = dialog.set_directory(start);
        }
        // macOS needs this on the main thread. Only the waiting may happen elsewhere.
        let picked = dialog.pick_folder();
        let (sender, receiver) = mpsc::channel();
        self.picking = Some(receiver);
        std::thread::spawn(move || {
            let path = pollster::block_on(picked).map(|picked| picked.path().to_owned());
            let _ = sender.send((folder, path));
        });
    }

    fn open_settings(&mut self) {
        if let Some(state) = &self.state {
            self.message = None;
            self.can_clean = None;
            self.screen = Screen::Settings(Box::new(first_draft(state.settings.clone())));
        }
    }

    /// Whether something can be changed or started.
    fn is_free(&self) -> bool {
        self.busy.is_none() && self.others.is_none()
    }

    fn chosen(&self) -> Option<BookStatus> {
        let listing = self.state.as_ref()?.listing.as_ref().ok()?;
        let (id, _) = self.book.as_ref()?;
        listing.books.iter().find(|book| book.id == *id).cloned()
    }

    fn chosen_playlist(&self) -> Option<&Playlist> {
        let music = self.state.as_ref()?.music.as_ref()?.as_ref().ok()?;
        let path = self.playlist.as_ref()?;
        music.playlists.iter().find(|p| p.path == *path)
    }

    fn workout_screen(&mut self, ui: &mut Ui) {
        let is_set_up = self.state.as_ref().is_some_and(|s| s.headphones.is_some());
        let connected = self.state.as_ref().is_some_and(|s| s.connected);
        Panel::top("status")
            .frame(padded(16, 12))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if self.state.is_some() {
                        let color = if connected { GO } else { DIM };
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.0, color);
                        ui.label(small(match (is_set_up, connected) {
                            (false, _) => "No headphones set up",
                            (_, true) => "Headphones connected",
                            (_, false) => "Headphones not connected",
                        }));
                    }
                    ui.add_enabled_ui(self.is_free(), |ui| {
                        if is_set_up && !connected && link(ui, "Look again").clicked() {
                            self.ask(Request::FindHeadphones, "Looking for the headphones");
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if link(ui, "Settings").clicked() {
                                self.open_settings();
                            }
                        });
                    });
                });
            });

        let book = self.chosen();
        Panel::bottom("start")
            .frame(padded(16, 14))
            .show_separator_line(false)
            .resizable(false)
            .show(ui, |ui| self.start_panel(ui, book.as_ref(), is_set_up));

        CentralPanel::default().frame(padded(16, 0)).show(ui, |ui| {
            ScrollArea::vertical().show(ui, |ui| {
                if self.state.is_none() {
                    return;
                }
                ui.add_enabled_ui(self.is_free(), |ui| {
                    ui.heading("What's for this workout?");
                    self.kinds(ui, book.as_ref());
                    ui.add_space(4.0);
                    match (self.kind, &book) {
                        (Kind::Music, book) => self.music(ui, book.as_ref()),
                        (Kind::Book, Some(book)) => self.book(ui, book),
                        (Kind::Book, None) => self.no_book(ui),
                    }
                });
            });
        });
    }

    /// The choice between a book and music.
    fn kinds(&mut self, ui: &mut Ui, book: Option<&BookStatus>) {
        let about_book = match book {
            Some(book) if book.is_finished() => format!("{}, finished", book.title),
            Some(book) => format!("{}, next part", book.title),
            None => "No books".into(),
        };
        let about_music = match self.state.as_ref().and_then(|state| state.music.as_ref()) {
            None => "Not set up".into(),
            Some(Err(_)) => "Folder not found".into(),
            Some(Ok(music)) => match music.playlists.len() {
                0 => "No songs".into(),
                1 => "1 playlist".into(),
                count => format!("{count} playlists"),
            },
        };
        let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
        ui.horizontal(|ui| {
            for (kind, title, about, color) in [
                (Kind::Book, "Audiobook", about_book, (BOOK, BOOK_PANEL)),
                (Kind::Music, "Music", about_music, (MUSIC, MUSIC_PANEL)),
            ] {
                let is_on = self.kind == kind;
                if style::card(ui, is_on, title, &about, width, color).clicked() && !is_on {
                    self.kind = kind;
                    self.message = None;
                    self.place = None;
                    self.heard = None;
                }
            }
        });
    }

    fn music(&mut self, ui: &mut Ui, book: Option<&BookStatus>) {
        let Some(state) = &self.state else { return };
        let (mut refresh, mut settings) = (false, false);
        match &state.music {
            None => {
                ui.label(
                    "Choose the folder with your music. Each folder of songs in it is a playlist.",
                );
                settings = ui.button("Open settings").clicked();
            }
            Some(Err(problem)) => {
                ui.colored_label(WARNING, problem);
                refresh = ui.button("Look again").clicked();
            }
            Some(Ok(music)) if music.playlists.is_empty() => {
                let folder = state.settings.music_dir.clone().unwrap_or_default();
                ui.label(format!("There are no songs in {}.", folder.display()));
                refresh = ui.button("Look again").clicked();
            }
            Some(Ok(music)) => {
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for playlist in &music.playlists {
                        let is_on = self.playlist.as_ref() == Some(&playlist.path);
                        let songs = songs_of(playlist.songs.len());
                        if style::choice(ui, is_on, &playlist.title, &songs, MUSIC).clicked() {
                            self.playlist = Some(playlist.path.clone());
                        }
                    }
                });
                let place = book.map_or_else(String::new, |book| {
                    format!(" Your place in {} stays at {}.", book.title, book.position)
                });
                ui.label(dim(format!("Shuffled each time.{place}")));
                refresh = link(ui, "Look for new songs").clicked();
            }
        }
        if let Some(Ok(music)) = &state.music {
            for problem in &music.problems {
                ui.label(dim(format!("Skipped {problem}")));
            }
        }
        if settings {
            self.open_settings();
        } else if refresh {
            self.ask(Request::Refresh, "Looking for your music");
        }
    }

    /// The library cannot be read, or is empty.
    fn no_book(&mut self, ui: &mut Ui) {
        let Some(state) = &self.state else { return };
        let library = state.settings.library_dir.clone().unwrap_or_default();
        match &state.listing {
            Err(problem) => ui.colored_label(WARNING, problem),
            Ok(listing) => {
                ui.label(format!("There are no books in {}.", library.display()));
                for problem in &listing.problems {
                    ui.label(dim(format!("Skipped {problem}")));
                }
                ui.label(dim("Each folder of audio files in it is a book."))
            }
        };
        if ui.button("Look again").clicked() {
            self.ask(Request::Refresh, "Looking for your books");
        }
    }

    fn book(&mut self, ui: &mut Ui, book: &BookStatus) {
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if link(ui, "Change book").clicked() {
                self.message = None;
                self.screen = Screen::Books;
            }
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.label(RichText::new(&book.title).size(17.0).strong());
            });
        });
        bar(ui, fraction(book), 6.0, BOOK);
        if self.place.is_some() || book.files_changed {
            self.place_editor(ui, book);
        } else {
            ui.horizontal(|ui| {
                if book.is_finished() {
                    ui.label(small("Finished"));
                } else if book.position == Position::START {
                    ui.label(small("Starts at the beginning"));
                } else {
                    ui.label(small(format!("Continues at {}", book.position)));
                }
                if link(ui, "Change place").clicked() {
                    self.message = None;
                    self.heard = None;
                    self.place = Some(book.position.to_string());
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(dim(format!("{} left", book.remaining())));
                });
            });
        }
        if let Some(chunk) = &book.last_chunk {
            self.last_workout(ui, book, chunk);
        }
    }

    fn place_editor(&mut self, ui: &mut Ui, book: &BookStatus) {
        if book.files_changed {
            ui.colored_label(
                WARNING,
                "The files of this book changed, so your place may be wrong. Correct it here, \
                 or save it as it is.",
            );
        }
        let text = self.place.get_or_insert_with(|| book.position.to_string());
        let (mut save, mut close) = (false, false);
        ui.horizontal(|ui| {
            let label = ui.label(small("Your place"));
            let field = ui
                .add(TextEdit::singleline(text).desired_width(80.0))
                .labelled_by(label.id);
            save = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            save |= ui.button("Save place").clicked();
            close = !book.files_changed && link(ui, "Cancel").clicked();
        });
        ui.label(dim(format!(
            "Of {}. For example 1:15:00 or 1h15m.",
            book.total
        )));
        if save {
            match text.parse() {
                Ok(position) => {
                    let request = Request::SetPosition {
                        book: book.id,
                        position,
                    };
                    self.ask(request, "Saving your place");
                }
                Err(e) => {
                    self.message = Some(Message {
                        text: format!("{e}."),
                        is_problem: true,
                    });
                }
            }
        } else if close {
            self.place = None;
            self.message = None;
        }
    }

    fn last_workout(&mut self, ui: &mut Ui, book: &BookStatus, chunk: &Chunk) {
        let length = chunk.listening_time();
        let Some(heard) = &mut self.heard else {
            ui.horizontal_wrapped(|ui| {
                ui.label(dim(format!("Last time: {} to {}", chunk.start, chunk.end)));
                if link(ui, "Didn't finish it?").clicked() {
                    self.message = None;
                    if !book.files_changed {
                        self.place = None;
                    }
                    self.heard = Some(minutes(length).into());
                }
                let is_set_up = self.state.as_ref().is_some_and(|s| s.headphones.is_some());
                if is_set_up && link(ui, "Send it again").clicked() {
                    let request = Request::LoadAgain {
                        book: book.id,
                        approved: Vec::new(),
                        cancel: CancelToken::new(),
                    };
                    self.ask(request, "Copying to the headphones");
                }
            });
            return;
        };
        let all = u64::from(minutes(length)).max(1);
        // The whole workout can be a little longer or shorter than full minutes.
        let time = |heard: u64| match heard {
            heard if heard >= all => length,
            heard => Length::from_ms(heard * MINUTE_MS).min(length),
        };
        let (mut save, mut close) = (false, false);
        Frame::new()
            .fill(style::PANEL)
            .corner_radius(8)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label("How much of the last workout did you hear?");
                ui.add(Slider::new(heard, 0..=all).suffix(" min").smart_aim(false));
                let place = match time(*heard) {
                    Length::ZERO => chunk.previous_position,
                    heard => (chunk.start + chunk.speed.book_time(heard)).min(chunk.end),
                };
                ui.label(dim(format!("The next one then starts near {place}.")));
                ui.horizontal(|ui| {
                    save = ui.button("Save").clicked();
                    close = link(ui, "Cancel").clicked();
                });
            });
        let heard = time(*heard);
        if save {
            let book = book.id;
            self.ask(Request::Heard { book, heard }, "Saving your place");
        } else if close {
            self.heard = None;
            self.message = None;
        }
    }

    /// The length, the button, and how it is going.
    fn start_panel(&mut self, ui: &mut Ui, book: Option<&BookStatus>, is_set_up: bool) {
        let playlist = self.chosen_playlist().map(|playlist| playlist.path.clone());
        let (is_ready, color) = match self.kind {
            Kind::Book => (book.is_some(), BOOK),
            Kind::Music => (playlist.is_some(), MUSIC),
        };
        if is_ready {
            ui.add_enabled_ui(self.is_free(), |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(self.minutes.to_string()).size(26.0).strong());
                    ui.label(RichText::new("minutes").color(DIM));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(dim(match (self.kind, book) {
                            (Kind::Book, Some(book)) => self.stops_at(book),
                            _ => "And one more song".into(),
                        }));
                    });
                });
                style::minutes_slider(ui, &mut self.minutes, color);
            });
        }
        ui.add_space(4.0);
        if self.busy.is_some() {
            self.progress(ui);
        } else if self.others.is_some() {
            self.ask_about_others(ui);
        } else if self.kind == Kind::Music {
            if let Some(playlist) = playlist {
                if go(ui, is_set_up, "Send to Headphones").clicked() {
                    let request = Request::SendMusic {
                        playlist,
                        length: Length::from_ms(u64::from(self.minutes) * MINUTE_MS),
                        approved: Vec::new(),
                        cancel: CancelToken::new(),
                    };
                    self.ask(request, "Choosing songs");
                }
                if !is_set_up {
                    ui.label(dim("Choose your headphones in Settings first."));
                }
            }
        } else if let Some(book) = book {
            let can_start = !book.is_finished() && !book.files_changed;
            let label = if is_set_up {
                "Send to Headphones"
            } else {
                "Make the file"
            };
            let mut to_headphones = go(ui, can_start, label).clicked().then_some(is_set_up);
            if is_set_up {
                ui.vertical_centered(|ui| {
                    ui.add_enabled_ui(can_start, |ui| {
                        if link(ui, "Only make the file").clicked() {
                            to_headphones = Some(false);
                        }
                    });
                });
            }
            if let Some(to_headphones) = to_headphones {
                self.place = None;
                self.heard = None;
                let request = Request::Start {
                    book: book.id,
                    length: Length::from_ms(u64::from(self.minutes) * MINUTE_MS),
                    to_headphones,
                    approved: Vec::new(),
                    cancel: CancelToken::new(),
                };
                self.ask(request, "Getting ready");
            }
        }
        self.show_message(ui);
    }

    /// Asks before deleting what Acidburn did not put on the headphones.
    fn ask_about_others(&mut self, ui: &mut Ui) {
        const SHOWN: usize = 4;
        let Some(files) = &self.others else { return };
        let bytes = files.iter().map(|file| file.bytes).sum();
        let (mut delete, mut close) = (false, false);
        Frame::new()
            .fill(style::PANEL)
            .corner_radius(8)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(
                    WARNING,
                    format!(
                        "On the headphones, but not from Acidburn: {}",
                        files_of(files.len(), bytes)
                    ),
                );
                for file in files.iter().take(SHOWN) {
                    ui.add(egui::Label::new(small(&file.path)).truncate());
                }
                if files.len() > SHOWN {
                    let all: Vec<_> = files.iter().map(|file| file.path.as_str()).collect();
                    ui.label(dim(format!("and {} more", files.len() - SHOWN)))
                        .on_hover_text(all.join("\n"));
                }
                ui.label(dim(
                    "Sending deletes this for good. Copy what you want to keep first.",
                ));
                ui.horizontal(|ui| {
                    delete = ui.button("Delete and send").clicked();
                    close = link(ui, "Cancel").clicked();
                });
            });
        if delete {
            let files = self.others.take().unwrap_or_default();
            if let Some(request) = self.last.take() {
                self.ask(request.with_approved(files), "Getting ready");
            }
        } else if close {
            self.others = None;
        }
    }

    fn stops_at(&self, book: &BookStatus) -> String {
        let speed = self
            .state
            .as_ref()
            .map_or(Speed::NORMAL, |state| state.settings.export.speed);
        let length = Length::from_ms(u64::from(self.minutes) * MINUTE_MS);
        let end = book.position + speed.book_time(length);
        if book.is_finished() {
            String::new()
        } else if end >= Position::START + book.total {
            "Goes to the end of the book".into()
        } else {
            format!("Stops near {end}")
        }
    }

    fn progress(&self, ui: &mut Ui) {
        let Some(busy) = &self.busy else { return };
        ui.horizontal(|ui| {
            if busy.done.is_none() {
                ui.spinner();
            }
            let is_cancelled = busy.cancel.as_ref().is_some_and(CancelToken::is_cancelled);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(cancel) = &busy.cancel
                    && !is_cancelled
                    && link(ui, "Cancel").clicked()
                {
                    cancel.cancel();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let what = if is_cancelled { "Stopping" } else { &busy.what };
                    ui.add(egui::Label::new(small(what)).truncate());
                });
            });
        });
        if let Some(done) = busy.done {
            bar(ui, done, 8.0, GO);
        }
    }

    fn show_message(&self, ui: &mut Ui) {
        if let Some(message) = &self.message {
            let color = if message.is_problem { WARNING } else { GO };
            // An ffmpeg error can be long.
            ScrollArea::vertical()
                .id_salt("message")
                .max_height(110.0)
                .show(ui, |ui| {
                    ui.label(small(&message.text).color(color));
                });
        }
    }

    fn books_screen(&mut self, ui: &mut Ui) {
        let mut chosen = None;
        let mut close = false;
        let mut refresh = false;
        CentralPanel::default()
            .frame(padded(16, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    close = link(ui, "Back").clicked();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        refresh = link(ui, "Look for new books").clicked();
                    });
                });
                ui.heading("Which book?");
                let Some(Ok(listing)) = self.state.as_ref().map(|state| &state.listing) else {
                    return;
                };
                ScrollArea::vertical().show(ui, |ui| {
                    for book in &listing.books {
                        let selected = self.book.as_ref().is_some_and(|(id, _)| *id == book.id);
                        let button = Button::selectable(selected, &book.title)
                            .wrap()
                            .min_size(egui::vec2(ui.available_width(), 30.0));
                        if ui.add(button).clicked() {
                            chosen = Some((book.id, book.title.clone()));
                        }
                        Frame::new()
                            .inner_margin(Margin::symmetric(12, 0))
                            .show(ui, |ui| {
                                bar(ui, fraction(book), 4.0, BOOK);
                                ui.label(dim(if book.files_changed {
                                    "Its files changed, so check your place".into()
                                } else if book.is_finished() {
                                    "Finished".into()
                                } else if book.position == Position::START {
                                    format!("Not started, {}", book.total)
                                } else {
                                    format!("At {}, {} left", book.position, book.remaining())
                                }));
                            });
                        ui.add_space(4.0);
                    }
                    for book in &listing.missing {
                        ui.label(dim(format!(
                            "{} is not in the library now. Your place is kept at {}.",
                            book.title, book.position
                        )));
                    }
                    for problem in &listing.problems {
                        ui.label(dim(format!("Skipped {problem}")));
                    }
                });
            });
        if chosen.is_some() {
            self.book = chosen;
            self.place = None;
            self.heard = None;
            close = true;
        }
        if close {
            self.screen = Screen::Workout;
        }
        if refresh {
            self.screen = Screen::Workout;
            self.ask(Request::Refresh, "Looking for your books");
        }
    }

    fn settings_screen(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let Screen::Settings(draft) = &self.screen else {
            return;
        };
        let Some(state) = &self.state else { return };
        let is_first = state.settings.library_dir.is_none() || state.settings.output_dir.is_none();
        let is_free = self.busy.is_none() && self.picking.is_none();
        let is_complete =
            draft.settings.library_dir.is_some() && draft.settings.output_dir.is_some();
        let headphones = draft.headphones.clone().or(state.headphones.clone());
        let (mut close, mut save, mut clean) = (false, false, None);
        let mut pick = None;

        Panel::bottom("save")
            .frame(padded(16, 14))
            .show_separator_line(false)
            .resizable(false)
            .show(ui, |ui| {
                if self.busy.is_some() {
                    self.progress(ui);
                } else {
                    save = go(ui, is_free && is_complete, "Save").clicked();
                }
                self.show_message(ui);
            });
        let Screen::Settings(draft) = &mut self.screen else {
            return;
        };
        CentralPanel::default()
            .frame(padded(16, 12))
            .show(ui, |ui| {
                if !is_first {
                    ui.add_enabled_ui(is_free, |ui| close = link(ui, "Back").clicked());
                }
                ui.heading(if is_first {
                    "Set up Acidburn"
                } else {
                    "Settings"
                });
                ScrollArea::vertical().show(ui, |ui| {
                    ui.add_enabled_ui(is_free, |ui| {
                        let settings = &mut draft.settings;
                        for (folder, name, about, path) in [
                            (
                                Folder::Library,
                                "Audiobooks",
                                "The folder with your books. They are never changed.",
                                &settings.library_dir,
                            ),
                            (
                                Folder::Output,
                                "Workouts",
                                "Where the files for your headphones are made.",
                                &settings.output_dir,
                            ),
                            (
                                Folder::Music,
                                "Music",
                                "If you want music too. Each folder of songs in it is a playlist.",
                                &settings.music_dir,
                            ),
                            (
                                Folder::Headphones,
                                "Headphones",
                                "Plug them in and choose their drive.",
                                &headphones,
                            ),
                        ] {
                            if folder_row(ui, name, about, path.as_deref()) {
                                pick = Some((folder, format!("{name} folder"), path.clone()));
                            }
                        }
                        ui.separator();
                        options(ui, settings);
                        if !is_first {
                            ui.separator();
                            match self.can_clean {
                                None => {
                                    if ui.button("Delete old workouts").clicked() {
                                        clean = Some(true);
                                    }
                                }
                                Some((files, bytes)) => {
                                    ui.label(format!(
                                        "Delete {} from the workouts folder? The last workout of \
                                     each book stays.",
                                        files_of(files, bytes)
                                    ));
                                    ui.horizontal(|ui| {
                                        if ui.button("Delete them").clicked() {
                                            clean = Some(false);
                                        }
                                        if link(ui, "Keep them").clicked() {
                                            self.can_clean = None;
                                        }
                                    });
                                }
                            }
                        }
                    });
                    ui.separator();
                    ui.label(dim(format!(
                        "Acidburn {}, free under the MIT licence. It uses FFmpeg and LAME, which \
                         are under the LGPL.",
                        acidburn_core::VERSION
                    )));
                    ui.hyperlink_to(
                        small("Guide, source code and licences"),
                        "https://github.com/THR3AT-dev/acidburn",
                    );
                });
            });

        if save {
            let request = Request::Save {
                settings: draft.settings.clone(),
                headphones: draft.headphones.clone(),
            };
            self.ask(request, "Saving");
        } else if close {
            self.message = None;
            self.can_clean = None;
            self.screen = Screen::Workout;
        } else if let Some(dry_run) = clean {
            self.ask(Request::Clean { dry_run }, "Looking for old workouts");
        } else if let Some((folder, title, start)) = pick {
            self.pick(folder, &title, start.as_deref(), frame);
        }
    }

    fn show_screen(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        if let Some(problem) = &self.broken {
            CentralPanel::default()
                .frame(padded(16, 16))
                .show(ui, |ui| {
                    ui.heading("Acidburn cannot go on");
                    ui.colored_label(WARNING, problem);
                });
            return;
        }
        match self.screen {
            Screen::Workout => self.workout_screen(ui),
            Screen::Books => self.books_screen(ui),
            Screen::Settings(_) => self.settings_screen(ui, frame),
        }
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.receive();
        if self.picking.is_some() {
            // The dialog does not wake us up.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        // A tiling desktop can make the window much larger than it needs.
        let window = ui.max_rect();
        ui.painter().rect_filled(window, 0.0, style::BACKGROUND);
        let content = egui::Rect::from_center_size(window.center(), window.size().min(MAX_SIZE));
        let mut column = ui.new_child(egui::UiBuilder::new().max_rect(content));
        self.show_screen(&mut column, frame);
    }

    /// Stops what is running, and waits until it has put everything in order: a workout that
    /// did not get to the headphones must not move the place in the book.
    fn on_exit(&mut self) {
        let Some(cancel) = self.busy.as_ref().and_then(|busy| busy.cancel.as_ref()) else {
            return;
        };
        cancel.cancel();
        while let Ok(event) = self.worker.events.recv() {
            if matches!(event, Event::Done(_)) {
                break;
            }
        }
    }
}

fn padded(x: i8, y: i8) -> Frame {
    Frame::new()
        .fill(style::BACKGROUND)
        .inner_margin(Margin::symmetric(x, y))
}

fn fraction(book: &BookStatus) -> f64 {
    book.position.as_ms() as f64 / book.total.as_ms().max(1) as f64
}

/// Rounded.
fn minutes(length: Length) -> u32 {
    let minutes = (length.as_ms() + MINUTE_MS / 2) / MINUTE_MS;
    minutes.try_into().unwrap_or(u32::MAX)
}

/// Suggests a folder for the workouts if there is none.
fn first_draft(mut settings: Settings) -> Draft {
    if settings.output_dir.is_none() {
        settings.output_dir = directories::UserDirs::new().map(|dirs| {
            let music = dirs.audio_dir().unwrap_or(dirs.home_dir());
            music.join("Acidburn workouts")
        });
    }
    Draft {
        settings,
        headphones: None,
    }
}

/// Returns whether the user wants to choose the folder.
fn folder_row(ui: &mut Ui, name: &str, about: &str, path: Option<&Path>) -> bool {
    let mut choose = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let button = ui.button("Choose");
            button.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Choose {name} folder"))
            });
            choose = button.clicked();
        });
    });
    match path {
        Some(path) => ui.label(small(path.display().to_string())),
        None => ui.label(small("Not chosen yet").color(BOOK)),
    };
    ui.label(dim(about));
    ui.add_space(6.0);
    choose
}

/// Only changes what the user touched, because the command line allows finer values.
fn options(ui: &mut Ui, settings: &mut Settings) {
    let number = |ui: &mut Ui, name: &str, value: DragValue<'_>| {
        ui.horizontal(|ui| {
            let label = ui.label(name);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(value).labelled_by(label.id).changed()
            })
            .inner
        })
        .inner
    };
    let or_off = |unit: &'static str| {
        move |value: f64, _: std::ops::RangeInclusive<usize>| match value as u64 {
            0 => "Off".to_owned(),
            value => format!("{value} {unit}"),
        }
    };

    let mut usual = settings.workout_length.map_or(60, minutes);
    let value = DragValue::new(&mut usual)
        .range(style::MINUTES)
        .clamp_existing_to_range(false)
        .suffix(" min");
    if number(ui, "Usual workout length", value) {
        settings.workout_length = Some(Length::from_ms(u64::from(usual) * MINUTE_MS));
    }

    let export = &mut settings.export;
    let mut percent = f64::from(export.speed.as_percent()) / 100.0;
    let value = DragValue::new(&mut percent)
        .range(0.5..=3.0)
        .speed(0.01)
        .max_decimals(2)
        .suffix("x");
    if number(ui, "Speed", value)
        && let Some(speed) = Speed::from_percent((percent * 100.0).round() as u32)
    {
        export.speed = speed;
    }

    let mut rewind = export.rewind.map_or(0, |length| length.as_ms() / 1000);
    let value = DragValue::new(&mut rewind)
        .range(0..=300)
        .custom_formatter(or_off("s"));
    if number(ui, "Repeat the end of the last one", value) {
        export.rewind = (rewind > 0).then(|| Length::from_secs(rewind));
    }

    let mut part = export.part_length.map_or(0, minutes);
    let value = DragValue::new(&mut part)
        .range(0..=120)
        .custom_formatter(or_off("min"));
    if number(ui, "Split into files of", value) {
        export.part_length = (part > 0).then(|| Length::from_ms(u64::from(part) * MINUTE_MS));
    }

    let mut at_pause = export.ending == Ending::Pause;
    if ui
        .checkbox(&mut at_pause, "End at a pause, up to 30 seconds off")
        .changed()
    {
        export.ending = if at_pause {
            Ending::Pause
        } else {
            Ending::Exact
        };
    }
}

#[cfg(test)]
mod tests;
