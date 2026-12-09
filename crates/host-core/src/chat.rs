//! In-memory chat owned by one desktop stream. Nothing is persisted or logged.
use std::{collections::VecDeque, time::{Duration, Instant}};
use streetlight_proto::control::{ChatAction, ChatAuthor, ChatMessage, ChatReply, MAX_CHAT_PAGE, valid_chat_text};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct LocalRequest {
    pub room: String,
    pub action: LocalAction,
}

#[derive(Deserialize)]
pub enum LocalAction { Since(u64), Post(String), End }

const HISTORY_LIMIT: usize = 48;
const BURST: usize = 5;
const WINDOW: Duration = Duration::from_secs(3);

pub struct ChatRoom {
    id: u64,
    open: bool,
    messages: VecDeque<ChatMessage>,
    rate: [VecDeque<Instant>; 2],
    next: u64,
}

impl ChatRoom {
    pub fn new(granted: bool) -> Self {
        Self { id: rand::random(), open: granted,
            messages: VecDeque::new(), rate: [VecDeque::new(), VecDeque::new()], next: 1 }
    }

    pub fn is_open(&self) -> bool { self.open }
    pub fn id(&self) -> u64 { self.id }

    pub fn close(&mut self) {
        self.open = false;
        self.messages.clear();
        for recent in &mut self.rate { recent.clear(); }
    }

    pub fn local(&mut self, request: LocalRequest) -> ChatReply {
        if request.room.parse::<u64>().ok() != Some(self.id) || !self.open { return ChatReply::Denied; }
        let action = match request.action {
            LocalAction::Since(after) => ChatAction::Since(after),
            LocalAction::Post(text) => ChatAction::Post(text),
            LocalAction::End => {
                self.close();
                return ChatReply::Closed;
            }
        };
        self.exchange(ChatAuthor::Host, action)
    }

    pub fn exchange(&mut self, author: ChatAuthor, action: ChatAction) -> ChatReply {
        self.exchange_at(author, action, Instant::now())
    }

    fn exchange_at(&mut self, author: ChatAuthor, action: ChatAction, now: Instant) -> ChatReply {
        if !self.open { return ChatReply::Denied; }
        match action {
            ChatAction::Since(after) => ChatReply::Page(self.messages.iter()
                .filter(|m| m.id > after).take(MAX_CHAT_PAGE).cloned().collect()),
            ChatAction::Post(text) => {
                if !valid_chat_text(&text) { return ChatReply::InvalidText; }
                let recent = &mut self.rate[usize::from(author == ChatAuthor::Viewer)];
                recent.retain(|at| now.saturating_duration_since(*at) < WINDOW);
                if recent.len() >= BURST { return ChatReply::RateLimited; }
                recent.push_back(now);
                let id = self.next;
                self.next += 1;
                if self.messages.len() >= HISTORY_LIMIT { self.messages.pop_front(); }
                self.messages.push_back(ChatMessage { id, author, text });
                ChatReply::Posted(id)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chat_has_independent_rates_bounded_history_and_no_history_after_close() {
        let mut room = ChatRoom::new(true);
        let start = Instant::now();
        for n in 0..72 {
            assert!(matches!(room.exchange_at(ChatAuthor::Host, ChatAction::Post("Hello 🐦".into()),
                start + Duration::from_secs(n)), ChatReply::Posted(_)));
        }
        for _ in 0..BURST {
            assert!(matches!(room.exchange_at(ChatAuthor::Viewer, ChatAction::Post("Hi".into()), start), ChatReply::Posted(_)));
        }
        assert!(matches!(room.exchange_at(ChatAuthor::Viewer, ChatAction::Post("Again".into()), start), ChatReply::RateLimited));
        assert!(matches!(room.exchange(ChatAuthor::Host, ChatAction::Post("\0".into())), ChatReply::InvalidText));
        assert_eq!(room.messages.len(), HISTORY_LIMIT);
        let ChatReply::Page(messages) = room.exchange(ChatAuthor::Viewer, ChatAction::Since(0)) else { panic!() };
        assert_eq!(messages.len(), MAX_CHAT_PAGE);
        assert!(messages[0].id > 1);
        assert!(matches!(room.exchange(ChatAuthor::Viewer, ChatAction::Since(77)), ChatReply::Page(messages) if messages.is_empty()));
        room.close();
        assert!(room.messages.is_empty());
        assert!(matches!(room.exchange(ChatAuthor::Viewer, ChatAction::Since(0)), ChatReply::Denied));
        assert!(matches!(ChatRoom::new(false).exchange(ChatAuthor::Host, ChatAction::Post("No grant".into())), ChatReply::Denied));
    }
}
