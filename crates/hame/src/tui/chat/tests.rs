use hame_proto::control::session::{Question, QuestionOption, SessionId};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use uuid::Uuid;

use super::*;

fn session(state: SessionState) -> SessionInfo {
    SessionInfo {
        id: SessionId::nil(),
        title: None,
        working_dir: "/w".into(),
        current_dir: "/w".into(),
        created_at: 0,
        archived: false,
        last_seq: 0,
        state,
        model: None,
        reasoning: None,
        mode: None,
    }
}

fn record(seq: Seq, event: SessionEvent) -> EventRecord {
    EventRecord {
        session: SessionId::nil(),
        seq,
        id: Uuid::now_v7(),
        ts: 0,
        event,
    }
}

fn requested(id: PromptId, tool: &str) -> SessionEvent {
    SessionEvent::PermissionRequested {
        id,
        tool_use_id: "t".into(),
        tool: tool.into(),
        detail: "d".into(),
        reason: "r".into(),
        suggestions: Vec::new(),
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The screen as text, one string per row.
fn screen(chat: &mut Chat) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    terminal.draw(|frame| chat.render(frame, 0)).unwrap();
    let buffer = terminal.backend().buffer();

    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect()
        })
        .collect()
}

#[test]
fn the_question_form_stays_on_its_last_question_until_the_answer_is_recorded() {
    let id = Uuid::now_v7();
    let option = |label: &str| QuestionOption {
        label: label.into(),
        description: String::new(),
        preview: None,
    };
    let mut chat = Chat::new(session(SessionState::Running));
    chat.feed(FeedItem::Item(SubscriptionItem::Event {
        record: Box::new(record(
            1,
            SessionEvent::QuestionAsked {
                id,
                tool_use_id: "t".into(),
                questions: vec![Question {
                    question: "Which?".into(),
                    header: "Pick".into(),
                    options: vec![option("A"), option("B")],
                    multi_select: false,
                }],
            },
        )),
    }));

    chat.key(key(KeyCode::Down));
    let action = chat.key(key(KeyCode::Enter));

    assert_eq!(
        action,
        Some(ChatAction::Question {
            id,
            reply: QuestionReply::Answered {
                answers: vec!["B".into()]
            }
        })
    );
    assert!(screen(&mut chat).iter().any(|row| row.contains("Which?")));
}

#[test]
fn an_open_prompt_older_than_the_first_page_is_found_by_paging_back() {
    let (answered, open) = (Uuid::now_v7(), Uuid::now_v7());
    let mut chat = Chat::new(session(SessionState::WaitingForApproval));
    chat.feed(FeedItem::Item(SubscriptionItem::Head {
        from_seq: 5,
        gap: true,
    }));
    chat.feed(FeedItem::Item(SubscriptionItem::CaughtUp { seq: 6 }));

    let before = chat.wants_history();
    chat.history(vec![
        record(4, requested(open, "Write")),
        record(
            3,
            SessionEvent::PermissionAnswered {
                id: answered,
                answer: Answer::Allow { remember: None },
            },
        ),
        record(2, requested(answered, "Bash")),
    ]);

    assert_eq!(before, Some(5));
    assert!(matches!(&chat.prompt, Some(Prompt::Permission { id, .. }) if *id == open));
    assert_eq!(chat.wants_history(), None);
}

#[test]
fn streamed_text_shows_once_after_its_block_is_stored() {
    let mut chat = Chat::new(session(SessionState::Running));
    chat.feed(FeedItem::Item(SubscriptionItem::Snapshot {
        response: 3,
        blocks: vec![LiveBlock {
            index: 0,
            kind: hame_proto::control::session::LiveKind::Text,
            tool: None,
            text: "Hello there".into(),
            delta_seq: 4,
        }],
    }));

    chat.feed(FeedItem::Item(SubscriptionItem::Event {
        record: Box::new(record(
            4,
            SessionEvent::BlockCompleted {
                index: 0,
                block: Block::text("Hello there"),
            },
        )),
    }));

    let shown = screen(&mut chat)
        .iter()
        .filter(|row| row.contains("Hello there"))
        .count();
    assert_eq!(shown, 1);
}
