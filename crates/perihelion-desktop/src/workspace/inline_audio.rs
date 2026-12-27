//! A sound file of the chat's folder that a reply shows, `![name](take.mp3)`,
//! played where it stands. Nothing is read or played before the reader asks.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Task, Window, base::Root, div,
};
use perihelion_core::ThreadId;

use super::{Surface, Workspace, file_links};
use crate::motion::Button;
use crate::theme;
use crate::voice::{self, Sound};

/// The most a sound file may hold; it is played from memory.
const MOST_BYTES: u64 = 64 * 1024 * 1024;

/// A sound a reply shows, as its image syntax writes it.
pub(super) struct SoundFile {
    pub url: String,
    /// The chat of the reply, when not the open one.
    pub chat: Option<ThreadId>,
}

/// Whether `url` names a local file of a format the player reads.
pub(super) fn is_sound(url: &str) -> bool {
    perihelion_engine::parse_file_link(url).is_some_and(|link| {
        Path::new(&link.path)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                ["wav", "mp3", "m4a", "aac", "aif", "aiff", "caf", "flac"]
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            })
    })
}

/// The one sound of the app's replies that is loading, playing or paused.
struct Playing {
    path: PathBuf,
    chat: ThreadId,
    /// Nothing while the file is read.
    sound: Option<Box<dyn Sound>>,
    paused: bool,
    /// Which request this is, so an older one's answer is dropped.
    turn: u64,
    _tick: Task<()>,
}

/// The window's, so that its sound ends with it.
#[derive(Default)]
pub(super) struct Player {
    playing: Option<Playing>,
    turns: u64,
}

/// The bytes of `path`, when it is a file within `folder`, links and all.
fn read_within(folder: &Path, path: &Path) -> Result<Vec<u8>, String> {
    let folder = folder.canonicalize().map_err(|error| error.to_string())?;
    let path = path.canonicalize().map_err(|error| error.to_string())?;
    if !path.starts_with(&folder) {
        return Err("it is outside the chat's folder".into());
    }
    // Asked before opening: opening a pipe waits for someone to write to it.
    if !path
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("it is not a file".into());
    }
    let file = std::fs::File::open(&path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(MOST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MOST_BYTES {
        return Err("it is too large".into());
    }
    Ok(bytes)
}

fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn workspace(window: &mut Window, cx: &App) -> Option<Entity<Workspace>> {
    let root = window.root::<Root>().flatten()?;
    root.read(cx).view().clone().downcast::<Workspace>().ok()
}

/// The play button, the file's name and how far it is.
pub(super) fn render(
    file: &SoundFile,
    name: &str,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let workspace = workspace(window, cx);
    let found = workspace.as_ref().and_then(|workspace| {
        let this = workspace.read(cx);
        let chat = (file.chat.clone()).or_else(|| Some(this.open.as_ref()?.thread.id.clone()))?;
        let path = file_links::file_in(&this.chat_folder(&chat)?, &file.url)?.0;
        Some((chat, path))
    });
    let current = workspace
        .as_ref()
        .and_then(|workspace| workspace.read(cx).sound.playing.as_ref())
        .filter(|playing| {
            (found.as_ref())
                .is_some_and(|(chat, path)| playing.chat == *chat && playing.path == *path)
        });
    let playing = current.is_some_and(|current| !current.paused);
    let time = current.and_then(|current| {
        let sound = current.sound.as_ref()?;
        Some(format!(
            "{} / {}",
            clock(sound.seconds()),
            clock(sound.duration())
        ))
    });
    let (icon, label) = if playing {
        (IconName::Pause, "Pause")
    } else {
        (IconName::Play, "Play")
    };
    let id = SharedString::from(format!("reply-sound-{}", file.url));
    let button = Button::new(id)
        .ghost()
        .xsmall()
        .icon(icon)
        .accessibility_label(format!("{label} {name}"))
        .tooltip(label)
        .disabled(found.is_none());
    let button = match (workspace, found) {
        (Some(workspace), Some((chat, path))) => button.on_click(move |_, _, cx| {
            workspace.update(cx, |this, cx| {
                this.toggle_sound(chat.clone(), path.clone(), cx)
            });
        }),
        _ => button,
    };
    h_flex()
        .gap_1p5()
        .px_1()
        .rounded(cx.theme().radius)
        .bg(theme::palette(cx).inset)
        .text_xs()
        .child(button)
        .child(div().max_w_64().truncate().child(name.to_owned()))
        .children(time.map(|time| div().text_color(cx.theme().muted_foreground).child(time)))
        .into_any_element()
}

impl Workspace {
    /// Plays `path`, or holds it when it plays already. Only one plays at once.
    fn toggle_sound(&mut self, chat: ThreadId, path: PathBuf, cx: &mut Context<Self>) {
        let Some(folder) = self.chat_folder(&chat) else {
            return;
        };
        let player = &mut self.sound;
        if let Some(current) = &mut player.playing
            && current.path == path
            && current.chat == chat
        {
            if let Some(sound) = &current.sound {
                current.paused = !current.paused;
                sound.set_paused(current.paused);
                cx.notify();
            }
            return;
        }
        player.turns += 1;
        let turn = player.turns;
        // Stops whatever played.
        player.playing = None;
        let read = path.clone();
        let bytes = cx
            .background_executor()
            .spawn(async move { read_within(&folder, &read) });
        let tick = cx.spawn(async move |this, cx| {
            let bytes = bytes.await;
            let started = this.update(cx, |this, cx| this.start_sound(turn, bytes, cx));
            if !started.unwrap_or(false) {
                return;
            }
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let going = this.update(cx, |this, cx| this.follow_sound(turn, cx));
                if !going.unwrap_or(false) {
                    return;
                }
            }
        });
        self.sound.playing = Some(Playing {
            path,
            chat,
            sound: None,
            paused: false,
            turn,
            _tick: tick,
        });
        cx.notify();
    }

    /// The folder `chat` works in.
    fn chat_folder(&self, chat: &ThreadId) -> Option<PathBuf> {
        match &self.open {
            Some(open) if open.thread.id == *chat => Some(open.workdir.clone()),
            _ => self.engine.workdir_of(chat).ok(),
        }
    }

    /// Whether `chat` is on screen.
    fn shows_chat(&self, chat: &ThreadId) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.thread.id == *chat)
            || (self.split.as_ref()).is_some_and(|split| split.thread.id == *chat)
            || matches!(self.surface(), Some(Surface::Thread(tab)) if self.tab_thread(tab) == Some(chat))
    }

    fn start_sound(
        &mut self,
        turn: u64,
        bytes: Result<Vec<u8>, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let wanted = self.sound.playing.as_ref().filter(|now| now.turn == turn);
        let Some(chat) = wanted.map(|current| current.chat.clone()) else {
            return false;
        };
        cx.notify();
        // Left while the file was read: nothing is to be heard.
        if !self.shows_chat(&chat) {
            self.sound.playing = None;
            return false;
        }
        match bytes.and_then(|bytes| voice::devices(cx).play(&bytes)) {
            Ok(sound) => {
                if let Some(current) = &mut self.sound.playing {
                    current.sound = Some(sound);
                }
                true
            }
            Err(error) => {
                // The next click asks again.
                self.sound.playing = None;
                self.error_line(format!("Can't play the sound: {error}"));
                false
            }
        }
    }

    /// Redraws the time, until the sound ends or its chat is left.
    fn follow_sound(&mut self, turn: u64, cx: &mut Context<Self>) -> bool {
        let Some(current) = self.sound.playing.as_ref().filter(|now| now.turn == turn) else {
            return false;
        };
        let over = !self.shows_chat(&current.chat)
            || (current.sound.as_ref()).is_none_or(|sound| sound.word().is_none());
        cx.notify();
        if over {
            self.sound.playing = None;
        }
        !over
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::shortcuts::tests::window_with_chats;
    use gpui_kit::AppContext as _;
    use std::sync::Arc;

    impl Workspace {
        fn toggle_open_sound(&mut self, path: PathBuf, cx: &mut Context<Self>) {
            let chat = self.open.as_ref().unwrap().thread.id.clone();
            self.toggle_sound(chat, path, cx);
        }
    }

    #[test]
    fn only_local_files_of_a_sound_format_get_a_player() {
        assert!(is_sound("take.mp3") && is_sound("./out/a%20b.WAV"));
        assert!(!is_sound("https://example.com/take.mp3"));
        assert!(!is_sound("//server/take.mp3"));
        assert!(!is_sound("take.ogg") && !is_sound("picture.png"));
        assert_eq!(clock(72.9), "1:12");
    }

    #[test]
    fn a_link_out_of_the_folder_is_not_read() {
        let folder = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("in.wav"), "in").unwrap();
        std::fs::write(elsewhere.path().join("out.wav"), "out").unwrap();
        assert_eq!(
            read_within(folder.path(), &folder.path().join("in.wav")).unwrap(),
            b"in"
        );
        assert!(read_within(folder.path(), &elsewhere.path().join("out.wav")).is_err());
        #[cfg(unix)]
        {
            let link = folder.path().join("link.wav");
            std::os::unix::fs::symlink(elsewhere.path().join("out.wav"), &link).unwrap();
            assert!(read_within(folder.path(), &link).is_err());
        }
    }

    #[gpui_kit::test]
    fn a_sound_plays_when_asked_and_holds_on_the_second_ask(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        let folder = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(folder.join("take.wav"), "sound").unwrap();
        let path = folder.join("take.wav");
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| this.toggle_open_sound(path.clone(), cx));
        })
        .unwrap();
        assert!(fake.0.lock().unwrap().played.is_empty(), "read first");
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().played, [b"sound".to_vec()]);
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| this.toggle_open_sound(path.clone(), cx));
        })
        .unwrap();
        assert!(fake.0.lock().unwrap().paused);
        assert_eq!(fake.0.lock().unwrap().played.len(), 1);
        fake.0.lock().unwrap().ended = true;
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().speaking, 0, "let go");
    }

    #[gpui_kit::test]
    fn the_button_in_a_reply_plays_its_file(cx: &mut gpui_kit::TestAppContext) {
        use crate::workspace::{Item, ItemKind, ItemStatus, upsert};
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        let folder = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(folder.join("take.wav"), "sound").unwrap();
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                let open = this.open.as_mut().unwrap();
                let changed = upsert(
                    &mut open.items,
                    Item {
                        id: perihelion_core::ItemId::generate(),
                        thread_id: ids[0].clone(),
                        run_id: None,
                        run_ordinal: 0,
                        session_id: None,
                        kind: ItemKind::AssistantMessage,
                        text: "Listen:\n\n![The take](take.wav)".into(),
                        detail: None,
                        status: ItemStatus::Completed,
                        run_status: None,
                        created_at: 1,
                    },
                );
                open.transcript.changed(changed);
                cx.notify();
            });
        })
        .unwrap();
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
        }
        assert!(fake.0.lock().unwrap().played.is_empty(), "never by itself");
        cx.update_window(window, |_, window, app| {
            window.click("reply-sound-take.wav", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().played, [b"sound".to_vec()]);
    }

    #[gpui_kit::test]
    fn a_sound_that_could_not_be_read_plays_once_it_can(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        let folder = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        let ask = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(window, |_, _, app| {
                owner.update(app, |this, cx| {
                    this.toggle_open_sound(folder.join("late.wav"), cx)
                });
            })
            .unwrap();
            cx.run_until_parked();
        };
        ask(cx);
        assert!(fake.0.lock().unwrap().played.is_empty());
        std::fs::write(folder.join("late.wav"), "late").unwrap();
        ask(cx);
        assert_eq!(fake.0.lock().unwrap().played, [b"late".to_vec()]);
    }

    #[gpui_kit::test]
    fn a_sound_in_a_chats_tab_plays_while_the_tab_is_shown(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                let shown = this.open.as_ref().unwrap().thread.id.clone();
                let other = ids.iter().find(|id| **id != shown).unwrap().clone();
                let folder = this.chat_folder(&other).unwrap();
                std::fs::write(folder.join("take.wav"), "tab").unwrap();
                this.settings.open_side_threads_in_main = false;
                this.open_helper(&other, false, window, cx);
                this.toggle_sound(other, folder.join("take.wav"), cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().played, [b"tab".to_vec()]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open_surface(Surface::Files, window, cx)
            });
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().speaking, 0, "its button is gone");
    }

    #[gpui_kit::test]
    fn a_sound_ends_with_its_window(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        let folder = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(folder.join("take.wav"), "sound").unwrap();
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                this.toggle_open_sound(folder.join("take.wav"), cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().speaking, 1);
        drop(owner);
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().speaking, 0);
    }

    #[gpui_kit::test]
    fn a_sound_of_a_chat_left_while_it_is_read_is_not_played(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        let folder = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        std::fs::write(folder.join("take.wav"), "sound").unwrap();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.toggle_open_sound(folder.join("take.wav"), cx);
                let shown = this.open.as_ref().unwrap().thread.id.clone();
                let other = ids.iter().find(|id| **id != shown).unwrap().clone();
                this.open_thread(&other, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(fake.0.lock().unwrap().played.is_empty());
    }

    #[gpui_kit::test]
    fn a_sound_in_a_split_pane_is_of_its_chats_folder(cx: &mut gpui_kit::TestAppContext) {
        use crate::workspace::{Item, ItemKind, ItemStatus};
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let fake = voice::fake::Fake::default();
        cx.update(|app| voice::install(Arc::new(fake.clone()), app));
        let own = tempfile::tempdir().unwrap();
        std::fs::write(own.path().join("take.wav"), "beside").unwrap();
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                let shown = this.open.as_ref().unwrap().thread.id.clone();
                let folder = this.open.as_ref().unwrap().workdir.clone();
                std::fs::write(folder.join("take.wav"), "open").unwrap();
                let other = ids.iter().find(|id| **id != shown).unwrap().clone();
                let mut thread = this.engine.thread_view(&other).unwrap().thread;
                thread.worktree_path = Some(own.path().to_str().unwrap().into());
                this.engine.store().update_thread(&thread).unwrap();
                this.open_split(&other, cx);
                this.split.as_mut().unwrap().items.push(Item {
                    id: perihelion_core::ItemId::generate(),
                    thread_id: other,
                    run_id: None,
                    run_ordinal: 0,
                    session_id: None,
                    kind: ItemKind::AssistantMessage,
                    text: "![The take](take.wav)".into(),
                    detail: None,
                    status: ItemStatus::Completed,
                    run_status: None,
                    created_at: 1,
                });
                cx.notify();
            });
        })
        .unwrap();
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| window.render_frame(app))
                .unwrap();
        }
        cx.update_window(window, |_, window, app| {
            window.click("reply-sound-take.wav", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(fake.0.lock().unwrap().played, [b"beside".to_vec()]);
    }
}
