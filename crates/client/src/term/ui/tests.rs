//! The window's content without a window: messages go in, simulated keys
//! and clicks too, and the requests that come out are checked.

use egui::{pos2, vec2, Event, RawInput, Rect};
use sshr_proto::term::TermHelloAck;

use super::*;

mod elsewhere;
mod live;

struct Window {
    ctx: egui::Context,
    ui: TermUi,
    /// The last frame asked for another one at once.
    repaint_now: bool,
}

impl Window {
    fn open() -> Window {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        crate::theme::apply(&ctx);
        let mut window = Window { ctx, ui: TermUi::new(13), repaint_now: false };
        window.frame(Vec::new());
        window
    }

    /// Connected, with session 1 on screen.
    fn with_session() -> Window {
        let mut window = Window::open();
        window.connect();
        window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
        window.ui.open(1);
        window.message(TermMessage::Snapshot { id: 1, data: b"hello\x1b[?2004h".to_vec() });
        window.frame(Vec::new());
        window.frame(Vec::new());
        window.ui.take_actions();
        window
    }

    fn connect(&mut self) {
        self.connect_to("x");
    }

    fn connect_to(&mut self, host_version: &str) {
        let ack = TermHelloAck { proto_version: 1, host_version: host_version.into(), home_dir: "/Users/me".into(), user: "me".into() };
        self.ui.on_event(TermEvent::State(ConnState::Connected(ack)));
    }

    fn disconnect(&mut self) {
        self.ui.on_event(TermEvent::State(ConnState::Reconnecting { reason: "网络没有响应".into() }));
    }

    fn message(&mut self, msg: TermMessage) {
        self.ui.on_event(TermEvent::Message(msg));
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.draw(events);
    }

    /// Draws without input until the picture stays the same.
    fn settle(&mut self) -> Vec<(String, Rect)> {
        for _ in 0..50 {
            let drawn = self.draw(Vec::new());
            if !self.repaint_now {
                return drawn;
            }
        }
        panic!("the picture never settles");
    }

    /// Runs one frame and returns the texts drawn in it with their places.
    fn draw(&mut self, events: Vec<Event>) -> Vec<(String, Rect)> {
        let screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1180.0, 760.0)));
        let ui = &mut self.ui;
        let input = RawInput { screen_rect, events, focused: true, ..RawInput::default() };
        let mut output = self.ctx.run_ui(input, |root| ui.show(root));
        // Nothing is drawn, and egui insists that textures are handled.
        output.textures_delta.clear();
        self.repaint_now = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay.is_zero();
        let visible = output.shapes.iter().filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => {
                let place = text.galley.rect.translate(text.pos.to_vec2());
                place.intersects(clipped.clip_rect).then(|| (text.galley.text().to_string(), place))
            }
            _ => None,
        });
        visible.collect()
    }

    /// Everything drawn, as one text.
    fn drawn(&mut self) -> String {
        self.settle().into_iter().map(|(text, _)| text + "\n").collect()
    }

    /// Clicks the first drawn text that contains `text`.
    #[track_caller]
    fn click(&mut self, text: &str) {
        let drawn = self.settle();
        let pos = drawn.iter().find(|(t, _)| t.contains(text)).unwrap_or_else(|| panic!("no {text:?} in {drawn:?}")).1.center();
        let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        self.frame(vec![Event::PointerMoved(pos), button(true)]);
        self.frame(vec![button(false)]);
    }

    /// Presses a key and returns the bytes sent to the session.
    fn press(&mut self, key: Key, modifiers: Modifiers) -> Vec<u8> {
        let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        self.frame(vec![event(true), event(false)]);
        self.typed()
    }

    fn typed(&mut self) -> Vec<u8> {
        let sent = self.ui.take_actions().into_iter().filter_map(|action| match action {
            UiAction::Send(TermMessage::Input { data, .. }) => Some(data),
            _ => None,
        });
        sent.flatten().collect()
    }

    fn sent(&mut self) -> Vec<TermMessage> {
        let actions = self.ui.take_actions().into_iter();
        actions.filter_map(|a| if let UiAction::Send(msg) = a { Some(msg) } else { None }).collect()
    }

    /// Like `sent`, without the history that is fetched when a session starts.
    fn requests(&mut self) -> Vec<TermMessage> {
        self.sent().into_iter().filter(|msg| *msg != TermMessage::ListHistory).collect()
    }

    fn text(&self) -> String {
        self.ui.shown.as_ref().map(|s| s.view.text()).unwrap_or_default()
    }
}

fn session(id: u64, state: SessionState) -> SessionInfo {
    SessionInfo {
        id,
        kind: SessionKind::Claude,
        cwd: "/Users/me/demo".into(),
        claude_session_id: Some("c".into()),
        title: "demo".into(),
        created_at: 0,
        last_active_at: 0,
        state,
        cols: 80,
        rows: 24,
    }
}

#[test]
fn keys_and_text_reach_the_session() {
    let mut window = Window::with_session();
    window.frame(vec![Event::Text("ls 中".into())]);
    assert_eq!(window.typed(), "ls 中".as_bytes());
    assert_eq!(window.press(Key::Tab, Modifiers::SHIFT), b"\x1b[Z");
    assert_eq!(window.press(Key::ArrowUp, Modifiers::NONE), b"\x1b[A");
    assert_eq!(window.press(Key::Escape, Modifiers::NONE), b"\x1b");
    // Still focused after keys that move the focus elsewhere.
    assert_eq!(window.press(Key::C, Modifiers::CTRL), b"\x03");
    window.message(TermMessage::Output { id: 1, data: b"\x1b[?1h".to_vec() });
    assert_eq!(window.press(Key::ArrowUp, Modifiers::NONE), b"\x1bOA");
    window.frame(vec![Event::Ime(egui::ImeEvent::Commit("你好".into()))]);
    assert_eq!(window.typed(), "你好".as_bytes());
}

#[test]
fn option_key_text_is_not_sent_twice() {
    let mut window = Window::with_session();
    let key = Event::Key { key: Key::B, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::ALT };
    window.frame(vec![key, Event::Text("b".into())]);
    assert_eq!(window.typed(), b"\x1bb");
    let modifiers = Modifiers::ALT | Modifiers::SHIFT;
    let key = Event::Key { key: Key::Period, physical_key: None, pressed: true, repeat: false, modifiers };
    window.frame(vec![key, Event::Text(">".into())]);
    assert_eq!(window.typed(), b"\x1b>");
}

#[test]
fn keys_are_dropped_without_a_connection_and_the_draft_waits() {
    let mut window = Window::with_session();
    window.disconnect();
    window.frame(vec![Event::Text("rm".into())]);
    assert_eq!(window.typed(), b"");
    window.ui.draft = "第一行\n第二行\n".into();
    window.ui.send_draft();
    assert_eq!((window.typed(), window.ui.draft.as_str()), (Vec::new(), ""));

    window.connect();
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
    assert_eq!(window.typed(), b"");
    window.message(TermMessage::Snapshot { id: 1, data: b"back\x1b[?2004h".to_vec() });
    assert_eq!(window.typed(), "\x1b[200~第一行\r第二行\x1b[201~\r".as_bytes());
    assert_eq!(window.text(), "back");
}

#[test]
fn queued_text_returns_to_the_input_box_when_the_session_is_lost() {
    let mut window = Window::with_session();
    window.disconnect();
    window.ui.draft = "先发的".into();
    window.ui.send_draft();
    window.ui.draft = "还在写的".into();
    window.connect();
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Lost)]));
    assert_eq!(window.ui.draft, "先发的\n还在写的");
    assert!(window.ui.input_open && window.ui.queued.is_empty());
}

#[test]
fn text_sent_into_a_dead_connection_returns_to_the_input_box() {
    let mut window = Window::with_session();
    window.ui.draft = "先发的".into();
    window.ui.send_draft();
    window.ui.draft = "还在写的".into();
    window.disconnect();
    assert_eq!(window.ui.draft, "先发的\n还在写的");
    assert!(window.ui.input_open);
    window.typed();

    // Not sent again by itself, and the explanation outlives the reconnect.
    window.connect();
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
    window.message(TermMessage::Snapshot { id: 1, data: b"back".to_vec() });
    assert_eq!(window.typed(), b"");
    assert!(window.ui.put_back.as_ref().unwrap().contains("可能没有送到"));
}

#[test]
fn connecting_again_by_hand_brings_the_session_back() {
    let mut window = Window::with_session();
    let failed = ConnState::Failed { failure: sshr_proto::term::reconnect::Failure::AuthFailed, message: "登录失败".into() };
    window.ui.on_event(TermEvent::State(failed));
    window.ui.draft = "等着的".into();
    window.ui.send_draft();
    window.ui.connect_by_hand();
    assert!(window.ui.take_actions().contains(&UiAction::Connect { password: None }));
    window.ui.on_event(TermEvent::State(ConnState::Connecting));
    window.connect();
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
    let (cols, rows) = window.ui.size;
    assert!(window.sent().contains(&TermMessage::Attach { id: 1, cols, rows }));
    window.message(TermMessage::Snapshot { id: 1, data: b"back".to_vec() });
    assert_eq!(window.typed(), "等着的\r".as_bytes());
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
    assert_eq!(window.sent(), []);
}

#[test]
fn only_a_window_of_the_sessions_size_answers_questions() {
    let mut window = Window::with_session();
    window.message(TermMessage::Output { id: 1, data: b"\x1b[5n".to_vec() });
    assert_eq!(window.typed(), b"");
    let (cols, rows) = window.ui.size;
    window.message(TermMessage::SessionChanged(SessionInfo { cols, rows, ..session(1, SessionState::Running) }));
    window.message(TermMessage::Output { id: 1, data: b"\x1b[5n".to_vec() });
    assert_eq!(window.typed(), b"\x1b[0n");
}

#[test]
fn a_later_snapshot_has_the_sessions_size() {
    let mut window = Window::with_session();
    window.message(TermMessage::SessionChanged(SessionInfo { cols: 10, ..session(1, SessionState::Running) }));
    window.message(TermMessage::Snapshot { id: 1, data: b"0123456789ab".to_vec() });
    assert_eq!(window.text(), "0123456789ab");
    let wrapped = window.ui.shown.as_mut().unwrap().view.process(b"\x1b[6n");
    assert_eq!(wrapped, b"\x1b[2;3R");
}

#[test]
fn a_session_is_created_once() {
    let mut window = Window::with_session();
    let create = |window: &mut Window| {
        window.ui.create(SessionKind::Shell, "~".into(), None);
        window.sent().len()
    };
    assert_eq!((create(&mut window), create(&mut window)), (1, 0));
    window.message(TermMessage::Error { code: ErrorCode::TooManySessions, message: "x".into() });
    assert_eq!(create(&mut window), 1);
    window.disconnect();
    window.connect();
    window.sent();
    assert_eq!(create(&mut window), 1);
}

#[test]
fn text_that_arrived_does_not_return() {
    let mut window = Window::with_session();
    let mut submit = |text: &str| {
        window.ui.draft = text.into();
        window.ui.send_draft();
        let ping = window.sent().into_iter().find_map(|m| if let TermMessage::Ping { seq } = m { Some(seq) } else { None });
        ping.expect("asks whether the text arrived")
    };
    let first = submit("一");
    submit("二");
    window.message(TermMessage::Pong { seq: first });
    window.disconnect();
    assert_eq!(window.ui.draft, "二");
}

#[test]
fn enter_sends_the_input_box_and_shift_enter_does_not() {
    let mut window = Window::with_session();
    window.ui.input_open = true;
    window.ui.focus = Some(draft_id());
    window.frame(Vec::new());
    window.frame(vec![Event::Text("a".into())]);
    assert_eq!(window.press(Key::Enter, Modifiers::SHIFT), b"");
    window.frame(vec![Event::Text("b".into())]);
    assert_eq!(window.ui.draft, "a\nb");
    assert_eq!(window.press(Key::Enter, Modifiers::NONE), b"\x1b[200~a\rb\x1b[201~\r");
    assert_eq!(window.ui.draft, "");
}

#[test]
fn switching_sessions_changes_the_subscription() {
    let mut window = Window::with_session();
    window.message(TermMessage::SessionChanged(session(2, SessionState::Running)));
    window.ui.open(2);
    let (cols, rows) = window.ui.size;
    assert_eq!(window.requests(), [TermMessage::Detach { id: 1 }, TermMessage::Attach { id: 2, cols, rows }]);
    // A late message of the old session changes nothing.
    window.message(TermMessage::Output { id: 1, data: b"old".to_vec() });
    assert_eq!(window.text(), "");
    window.message(TermMessage::Removed { id: 2 });
    assert!(window.ui.shown.is_none());
}

#[test]
fn a_lost_session_is_restarted_at_this_windows_size() {
    let mut window = Window::open();
    window.connect();
    window.message(TermMessage::Sessions(vec![session(3, SessionState::Lost)]));
    window.ui.take_actions();
    window.ui.open(3);
    assert_eq!(window.sent(), []);
    window.frame(Vec::new());
    window.message(TermMessage::Created(session(3, SessionState::Running)));
    let (cols, rows) = window.ui.size;
    assert_eq!(window.requests(), [TermMessage::Resize { id: 3, cols, rows }]);
}

#[test]
fn the_window_in_front_decides_the_size() {
    let mut window = Window::with_session();
    window.message(TermMessage::SessionChanged(SessionInfo { cols: 40, ..session(1, SessionState::Running) }));
    assert_eq!(window.sent(), []);
    window.ui.on_focus();
    let (cols, rows) = window.ui.size;
    assert_eq!(window.sent(), [TermMessage::Resize { id: 1, cols, rows }]);
}

#[test]
fn directory_errors_stay_in_the_dialog() {
    let mut window = Window::with_session();
    window.ui.dialog = Some(Dialog::NewClaude(NewClaude::default()));
    window.message(TermMessage::Error { code: ErrorCode::BadDirectory, message: "目录不存在".into() });
    assert!(matches!(&window.ui.dialog, Some(Dialog::NewClaude(d)) if d.error.is_some()));
    assert!(window.ui.error.is_none());
    window.message(TermMessage::Created(session(5, SessionState::Running)));
    assert!(window.ui.dialog.is_none());
}

#[test]
fn a_lost_session_restarted_elsewhere_is_followed_again() {
    // The second kind had ended before the service restarted, so the host
    // refuses to show it, too.
    for ended in [SessionState::Lost, SessionState::Exited { code: 0 }] {
        let mut window = Window::with_session();
        window.disconnect();
        window.connect();
        window.message(TermMessage::Sessions(vec![session(1, ended)]));
        if ended != SessionState::Lost {
            window.message(TermMessage::Error { code: ErrorCode::InvalidRequest, message: "x".into() });
        }
        window.sent();
        window.message(TermMessage::SessionChanged(session(1, SessionState::Running)));
        let (cols, rows) = window.ui.size;
        assert_eq!(window.requests(), [TermMessage::Attach { id: 1, cols, rows }], "{ended:?}");
        window.message(TermMessage::SessionChanged(session(1, SessionState::Running)));
        assert_eq!(window.sent(), []);
        window.message(TermMessage::Snapshot { id: 1, data: b"new".to_vec() });
        window.frame(vec![Event::Text("ls".into())]);
        assert_eq!((window.text().as_str(), window.typed()), ("new", b"ls".to_vec()));
    }
}

#[test]
fn a_lost_session_restarted_elsewhere_while_disconnected_is_followed_again() {
    let mut window = Window::with_session();
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Lost)]));
    window.disconnect();
    window.connect();
    window.sent();
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
    let (cols, rows) = window.ui.size;
    assert_eq!(window.sent(), [TermMessage::Attach { id: 1, cols, rows }]);
}

#[test]
fn a_restart_is_followed_once_whoever_wins() {
    let mut window = Window::with_session();
    let lose_and_restart = |window: &mut Window| {
        window.message(TermMessage::Sessions(vec![session(1, SessionState::Lost)]));
        window.ui.restart(1);
        window.sent();
        window.message(TermMessage::SessionChanged(session(1, SessionState::Running)));
        assert_eq!(window.requests(), []);
    };
    let (cols, rows) = window.ui.size;
    lose_and_restart(&mut window);
    window.message(TermMessage::Created(session(1, SessionState::Running)));
    assert_eq!(window.sent(), [TermMessage::Resize { id: 1, cols, rows }]);
    // Another client was faster, and the host refuses the second restart.
    lose_and_restart(&mut window);
    window.message(TermMessage::Error { code: ErrorCode::InvalidRequest, message: "x".into() });
    assert_eq!(window.sent(), [TermMessage::Attach { id: 1, cols, rows }]);
}

/// Where the cursor ends up shows at which width the picture was restored.
fn cursor_after(window: &mut Window, id: u64, columns: u16) -> Vec<u8> {
    let data = vec![b'x'; usize::from(columns) + 5];
    window.message(TermMessage::Snapshot { id, data });
    window.ui.shown.as_mut().unwrap().view.process(b"\x1b[6n")
}

#[test]
fn the_first_snapshot_has_the_size_it_was_asked_for_with() {
    let mut window = Window::with_session();
    window.message(TermMessage::SessionChanged(session(2, SessionState::Running)));
    window.ui.open(2);
    window.sent();
    let (cols, rows) = window.ui.size;
    let wider = (cols + 20, rows);
    window.ui.set_size(wider);
    assert_eq!(window.sent(), [TermMessage::Resize { id: 2, cols: wider.0, rows }]);
    assert_eq!(cursor_after(&mut window, 2, cols), b"\x1b[2;6R");
    window.message(TermMessage::SessionChanged(SessionInfo { cols: wider.0, rows, ..session(2, SessionState::Running) }));
    assert_eq!(cursor_after(&mut window, 2, wider.0), b"\x1b[2;6R");

    // A session the host just started has the size it was reported with.
    window.message(TermMessage::Created(session(3, SessionState::Running)));
    assert_eq!(cursor_after(&mut window, 3, 80), b"\x1b[2;6R");
}

#[test]
fn a_size_changed_during_the_reconnect_follows_the_attach() {
    let mut window = Window::with_session();
    let (cols, rows) = window.ui.size;
    window.disconnect();
    window.connect();
    window.sent();
    // The connection attaches again by itself, with the last size it was told.
    window.ui.set_size((cols + 20, rows));
    assert_eq!(window.sent(), []);
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
    assert_eq!(window.sent(), [TermMessage::Resize { id: 1, cols: cols + 20, rows }]);
    assert_eq!(cursor_after(&mut window, 1, cols), b"\x1b[2;6R");
}

#[test]
fn a_first_snapshot_made_after_the_resize_has_the_new_size() {
    let mut window = Window::with_session();
    window.message(TermMessage::SessionChanged(session(2, SessionState::Running)));
    window.ui.open(2);
    let (cols, rows) = (window.ui.size.0 + 20, window.ui.size.1);
    window.ui.set_size((cols, rows));
    // The host dropped the snapshot of the attach, which comes before this.
    window.message(TermMessage::SessionChanged(SessionInfo { cols, rows, ..session(2, SessionState::Running) }));
    assert_eq!(cursor_after(&mut window, 2, cols), b"\x1b[2;6R");
}

#[test]
fn a_refused_attach_does_not_end_the_restart() {
    let mut window = Window::open();
    window.connect();
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Exited { code: 0 })]));
    window.ui.open(1);
    window.ui.restart(1);
    window.sent();
    window.message(TermMessage::Error { code: ErrorCode::InvalidRequest, message: "no picture".into() });
    assert!(window.ui.creating);
    window.message(TermMessage::SessionChanged(session(1, SessionState::Running)));
    assert_eq!(window.requests(), []);
    window.message(TermMessage::Created(session(1, SessionState::Running)));
    let (cols, rows) = window.ui.size;
    assert_eq!(window.sent(), [TermMessage::Resize { id: 1, cols, rows }]);

    // The second refusal is the answer to the restart.
    window.message(TermMessage::SessionChanged(session(2, SessionState::Exited { code: 0 })));
    window.ui.open(2);
    window.ui.restart(2);
    for creating in [true, false] {
        window.message(TermMessage::Error { code: ErrorCode::InvalidRequest, message: "x".into() });
        assert_eq!(window.ui.creating, creating);
    }
}

#[test]
fn nothing_is_attached_before_the_list_arrives() {
    let mut window = Window::with_session();
    window.disconnect();
    window.ui.connect_by_hand();
    window.connect();
    window.sent();
    window.message(TermMessage::SessionChanged(session(2, SessionState::Running)));
    assert_eq!(window.requests(), []);
    // The last picture of a session that has ended is wanted as well.
    let ended = session(1, SessionState::Exited { code: 0 });
    window.message(TermMessage::Sessions(vec![ended, session(2, SessionState::Running)]));
    let (cols, rows) = window.ui.size;
    assert_eq!(window.sent(), [TermMessage::Attach { id: 1, cols, rows }]);
}
