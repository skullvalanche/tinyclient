//! One account's custom emoji for one Space (or all of an account), shared by the full picker
//! and the composer's `:` completion. It pages `Request::Catalog`, fetches the pictures its
//! surfaces show, and keeps their paths as they land.

use super::emoji::Custom;
use crate::client::ask_async;
use crate::gui::people::ask_later;
use gpui::Context;
use protocol::{AccountKey, CatalogItem, CatalogKind, Key, MediaFile, Request, Response};
use std::collections::HashSet;

/// Enough pages for any server's list: catalogs page 200 at a time.
const PAGES: usize = 128;

pub struct EmojiCatalog {
    account: AccountKey,
    space: Option<Key>,
    customs: Vec<Custom>,
    loaded: bool,
    loading: bool,
    generation: u64,
    /// Bumped whenever `customs` is replaced as a list; a picture's path landing leaves it alone.
    revision: u64,
    fetched: HashSet<String>,
}

fn custom(item: CatalogItem) -> Custom {
    // A Unicode favourite has no file. Wrapping it as `:glyph:` would draw a blank tile.
    let glyph = item.file.is_none() && !item.name.starts_with(':') && !item.id.starts_with("emoji:");
    Custom {
        name: if glyph || item.name.starts_with(':') { item.name } else { format!(":{}:", item.name) },
        id: if glyph { String::new() } else { item.id },
        file: item.file,
        pack: item.pack,
        animated: item.animated,
    }
}

impl EmojiCatalog {
    pub fn new(account: AccountKey, space: Option<Key>) -> EmojiCatalog {
        EmojiCatalog {
            account,
            space,
            customs: Vec::new(),
            loaded: false,
            loading: false,
            generation: 0,
            revision: 0,
            fetched: HashSet::new(),
        }
    }

    pub fn customs(&self) -> &[Custom] {
        &self.customs
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn has_loaded(&self) -> bool {
        self.loaded
    }

    /// Ask for the whole list once: every surface looking at this account and Space shares it.
    pub fn ensure(&mut self, cx: &mut Context<Self>) {
        if self.loaded || self.loading {
            return;
        }
        self.load(false, cx);
    }

    /// Ask the network again, replacing what surfaces show as pages arrive.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(true, cx);
    }

    /// Read the catalog again from chatd without forcing the adapter to refetch it.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(false, cx);
    }

    fn load(&mut self, refresh: bool, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.loading = true;
        self.loaded = false;
        let account = self.account.clone();
        let space = self.space.clone();
        let this = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let mut customs: Vec<Custom> = Vec::new();
            let mut cursor = None;
            let mut failed = false;
            for _ in 0..PAGES {
                let request = Request::Catalog {
                    account: account.clone(),
                    kind: CatalogKind::Emoji,
                    space: space.clone(),
                    query: String::new(),
                    cursor: cursor.clone(),
                    refresh: refresh && cursor.is_none(),
                };
                let Ok(Response::Catalog { items, cursor: next }) = ask_async(request).await else {
                    failed = true;
                    break;
                };
                customs.extend(items.into_iter().map(custom));
                let shown = customs.clone();
                let mut stale = false;
                let _ = this.update(cx, |catalog, cx| {
                    if catalog.generation != generation {
                        stale = true;
                        return;
                    }
                    catalog.customs = shown;
                    catalog.revision = catalog.revision.wrapping_add(1);
                    cx.notify();
                });
                if stale {
                    return;
                }
                cursor = next;
                if cursor.is_none() {
                    break;
                }
            }
            let _ = this.update(cx, |catalog, cx| {
                if catalog.generation != generation {
                    return;
                }
                catalog.loading = false;
                catalog.loaded = !failed;
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask for pictures a surface is about to draw; each id only once until it lands or fails.
    pub fn want(&mut self, ids: Vec<String>, edge: u32, cx: &mut Context<Self>) {
        let ids: Vec<String> = ids.into_iter().filter(|id| self.fetched.insert(id.clone())).collect();
        if ids.is_empty() {
            return;
        }
        let request = Request::Fetch { account: self.account.clone(), ids, size: Some(edge), retry: false, span: None };
        let this = cx.weak_entity();
        ask_later(cx, request, move |answer, cx| {
            if let Ok(Response::Media { files }) = answer {
                let _ = this.update(cx, |catalog, cx| {
                    for file in files.iter().filter(|file| file.path.is_some()) {
                        catalog.media_landed(file, cx);
                    }
                });
            }
        });
    }

    /// A file landed, failed or was dropped from the queue. Done or not, a cell still on screen
    /// may ask for it again; a failure leaves a path that already landed where it is.
    pub fn media_landed(&mut self, file: &MediaFile, cx: &mut Context<Self>) {
        self.fetched.remove(&file.id);
        let mut hit = false;
        for custom in &mut self.customs {
            if let Some(held) = custom.file.as_mut().filter(|held| held.id == file.id) {
                if file.path.is_some() {
                    held.path = file.path.clone();
                }
                hit = true;
            }
        }
        if hit {
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;
    use protocol::MediaKind;

    #[test]
    fn unicode_favorites_stay_glyphs_and_custom_emoji_keep_their_ids() {
        let glyph = custom(CatalogItem {
            id: "😀".into(),
            name: "😀".into(),
            file: None,
            pack: "Favorites".into(),
            animated: false,
            set: String::new(),
            locked: false,
        });
        assert_eq!((glyph.name.as_str(), glyph.id.as_str(), glyph.file.is_none()), ("😀", "", true));
        let file = MediaFile::new("emoji:1", MediaKind::Emoji);
        let custom = custom(CatalogItem {
            id: "emoji:1".into(),
            name: ":party:".into(),
            file: Some(file),
            pack: "Guild".into(),
            animated: true,
            set: String::new(),
            locked: false,
        });
        assert_eq!((custom.name.as_str(), custom.id.as_str(), custom.animated), (":party:", "emoji:1", true));
    }

    #[cfg(feature = "gui-shot")]
    #[gpui::test]
    fn a_catalog_hears_a_custom_emoji_land_or_be_dropped_and_keeps_a_landed_path(cx: &mut gpui::TestAppContext) {
        let catalog = cx.new(|_| EmojiCatalog::new(AccountKey { network: protocol::Network::Mattermost, account: "mm".into() }, None));
        catalog.update(cx, |catalog, cx| {
            let file = MediaFile::new("emoji:party:1", MediaKind::Emoji);
            catalog.customs.push(Custom {
                name: ":party:".into(),
                id: file.id.clone(),
                file: Some(file.clone()),
                pack: String::new(),
                animated: false,
            });
            catalog.fetched.insert(file.id.clone());
            let landed = MediaFile { path: Some("/tmp/party.png".into()), ..file.clone() };
            catalog.media_landed(&landed, cx);
            assert_eq!(catalog.customs[0].file.as_ref().and_then(|file| file.path.as_deref()), Some("/tmp/party.png"));
            assert!(!catalog.fetched.contains(&file.id), "a landed picture is not asked for again");
            // A dropped download: the cell may ask again, and an old path is not erased.
            catalog.fetched.insert(file.id.clone());
            catalog.media_landed(&MediaFile { path: None, failed: Some("the line dropped".into()), ..file.clone() }, cx);
            assert!(!catalog.fetched.contains(&file.id), "a pathless announcement lets the visible cell ask again");
            assert_eq!(catalog.customs[0].file.as_ref().and_then(|file| file.path.as_deref()), Some("/tmp/party.png"));
        });
    }
}
