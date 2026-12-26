//! Merging a fetched page of messages into the open conversation, following chatd's store the
//! way the GPUI client's `gui/conversation/pages.rs` does: a page is authoritative over the
//! range it covers, and a settled message carrying a `client_id` replaces the pending/failed
//! row whose id is that `client_id`.

use protocol::{Message, Page, SendState};
use std::collections::{HashMap, HashSet};

type Order = (i64, u32, u8, i64, usize, String);

fn order(message: &Message) -> Order {
    message.rank()
}

/// What a fetched page covers. `None` is open-ended.
struct Covered {
    from: Option<(Order, bool)>,
    to: Option<(Order, bool)>,
}

impl Covered {
    fn before(&self, at: &Order) -> bool {
        self.from
            .as_ref()
            .is_some_and(|(from, inclusive)| at < from || (!inclusive && at == from))
    }

    fn after(&self, at: &Order) -> bool {
        self.to
            .as_ref()
            .is_some_and(|(to, inclusive)| at > to || (!inclusive && at == to))
    }
}

#[derive(Debug, Clone)]
pub struct Merged {
    pub messages: Vec<Message>,
    pub older: bool,
    pub newer: bool,
    /// Pending/failed row ids (client_ids) replaced by a settled message's id.
    pub replaced: HashMap<String, String>,
}

/// Merges `found` (the answer to `page`) into `held` (oldest first). `None` means the answer
/// does not apply to what is held (a missing anchor, or an empty Around answer).
pub fn merge(
    held: Vec<Message>,
    held_older: bool,
    held_newer: bool,
    page: &Page,
    mut found: Vec<Message>,
    older: bool,
    newer: bool,
) -> Option<Merged> {
    let anchor = |id: &str| held.iter().find(|message| message.id == id).map(order);
    match page {
        Page::Before { id } => {
            anchor(id)?;
        }
        Page::After { id } => {
            anchor(id)?;
        }
        Page::Around { .. } if found.is_empty() => return None,
        _ => {}
    }
    found.sort_by_key(order);
    let first = found.first().map(order);
    let last = found.last().map(order);
    let anchor_order = match page {
        Page::Before { id } | Page::After { id } => anchor(id),
        _ => None,
    };
    let covered = match page {
        Page::Newest => Covered {
            from: first.map(|first| (first, true)),
            to: None,
        },
        Page::Before { .. } => Covered {
            from: first.filter(|_| older).map(|first| (first, true)),
            to: anchor_order.map(|anchor| (anchor, false)),
        },
        Page::After { .. } => Covered {
            from: anchor_order.map(|anchor| (anchor, false)),
            to: last.filter(|_| newer).map(|last| (last, true)),
        },
        Page::Around { .. } => Covered {
            from: first.filter(|_| older).map(|first| (first, true)),
            to: last.filter(|_| newer).map(|last| (last, true)),
        },
    };
    let before = held
        .iter()
        .take_while(|message| covered.before(&order(message)))
        .count();
    let after = held
        .iter()
        .rev()
        .take_while(|message| covered.after(&order(message)))
        .count();
    // Everything held is on one side of the answer: there may be a gap between them.
    let apart = !held.is_empty()
        && (before == held.len() || after == held.len())
        && !matches!(page, Page::Before { .. } | Page::After { .. });

    let mut answered: HashSet<String> = HashSet::with_capacity(found.len());
    let mut answered_clients: HashSet<String> = HashSet::new();
    found.retain(|message| {
        if let Some(client_id) = &message.client_id {
            if !client_id.is_empty() {
                answered_clients.insert(client_id.clone());
            }
        }
        answered.insert(message.id.clone())
    });
    let mut replaced = HashMap::new();
    for message in &found {
        if let Some(client_id) = &message.client_id {
            if !client_id.is_empty() && client_id != &message.id {
                replaced.insert(client_id.clone(), message.id.clone());
            }
        }
    }
    let keep = |held: &Message| {
        !answered.contains(&held.id)
            && (held.state == SendState::Sent || !answered_clients.contains(&held.id))
    };
    let kept_before = !apart && before > 0;
    let kept_after = !apart && after > 0;
    let mut next = Vec::with_capacity(found.len() + before + after);
    if kept_before {
        next.extend(held[..before].iter().filter(|message| keep(message)).cloned());
    }
    next.extend(found);
    if kept_after {
        next.extend(
            held[held.len() - after..]
                .iter()
                .filter(|message| keep(message))
                .cloned(),
        );
    }

    // `older`/`newer` describe the page; keep the held flag when that end is kept.
    let next_older = if kept_before { held_older } else { older };
    let next_newer = if kept_after { held_newer } else { newer };
    Some(Merged {
        messages: next,
        older: next_older,
        newer: next_newer,
        replaced,
    })
}
