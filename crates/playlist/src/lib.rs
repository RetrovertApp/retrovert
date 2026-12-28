//! Host-agnostic playlist storage, persistence, and playback ordering.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fmt;

const FORMAT_VERSION: u32 = 2;

/// Stable identifier for a stored playlist.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PlaylistId(u64);

impl PlaylistId {
    /// Wraps a raw numeric identifier.
    #[must_use]
    pub const fn from_raw(value: u64) -> Self {
        Self(value)
    }

    /// Returns the underlying numeric identifier.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Stable identifier for an item within a playlist.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ItemId(u64);

impl ItemId {
    /// Wraps a raw numeric identifier.
    #[must_use]
    pub const fn from_raw(value: u64) -> Self {
        Self(value)
    }

    /// Returns the underlying numeric identifier.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Caller-owned fields accepted when an item is appended.
pub struct ItemSpec<P> {
    /// Host-defined media identity (for example, a file path or URI).
    pub identity: String,
    /// Zero-based subsong index.
    pub subsong: u32,
    /// Display title.
    pub title: String,
    /// Display artist or composer.
    pub artist: String,
    /// Track duration in milliseconds, or `0` if unknown.
    pub duration_ms: u32,
    /// Host-defined payload attached to the item.
    pub payload: P,
}

impl<P> ItemSpec<P> {
    /// Creates an item specification with empty metadata defaults.
    pub fn new(identity: impl Into<String>, payload: P) -> Self {
        Self {
            identity: identity.into(),
            subsong: 0,
            title: String::new(),
            artist: String::new(),
            duration_ms: 0,
            payload,
        }
    }
}

/// One stored playlist item with an engine-minted stable id.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Item<P> {
    #[serde(skip_serializing)]
    id: ItemId,
    /// Host-defined media identity.
    pub identity: String,
    /// Zero-based subsong index.
    pub subsong: u32,
    /// Display title.
    pub title: String,
    /// Display artist or composer.
    pub artist: String,
    /// Track duration in milliseconds, or `0` if unknown.
    pub duration_ms: u32,
    /// Host-defined payload attached to the item.
    pub payload: P,
}

impl<P> Item<P> {
    /// Returns this item's stable identifier.
    #[must_use]
    pub const fn id(&self) -> ItemId {
        self.id
    }
}

/// An ordered list of items and its revision tracking state.
pub struct Playlist<P> {
    id: PlaylistId,
    name: Option<String>,
    items: Vec<Item<P>>,
    content_revision: u64,
    structure_revision: u64,
    last_saved_revision: u64,
}

impl<P> Playlist<P> {
    /// Returns this playlist's stable identifier.
    #[must_use]
    pub const fn id(&self) -> PlaylistId {
        self.id
    }

    /// Returns the playlist name, or `None` if anonymous.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Reports whether this playlist has no name.
    #[must_use]
    pub fn is_anonymous(&self) -> bool {
        self.name.is_none()
    }

    /// Returns the ordered slice of items in this playlist.
    #[must_use]
    pub fn items(&self) -> &[Item<P>] {
        &self.items
    }

    /// Looks up an item by its stable identifier.
    #[must_use]
    pub fn item(&self, id: ItemId) -> Option<&Item<P>> {
        self.items.iter().find(|item| item.id == id)
    }

    /// Monotonic counter incremented on every content or structure edit.
    #[must_use]
    pub const fn content_revision(&self) -> u64 {
        self.content_revision
    }

    /// Monotonic counter incremented on structural edits (rename, reorder, edit, remove).
    #[must_use]
    pub const fn structure_revision(&self) -> u64 {
        self.structure_revision
    }

    /// The last content revision acknowledged as saved.
    #[must_use]
    pub const fn last_saved_revision(&self) -> u64 {
        self.last_saved_revision
    }

    /// Reports whether unsaved changes exist.
    #[must_use]
    pub const fn is_dirty(&self) -> bool {
        self.content_revision != self.last_saved_revision
    }

    fn item_index(&self, id: ItemId) -> Option<usize> {
        self.items.iter().position(|item| item.id == id)
    }

    fn touch_content(&mut self) {
        self.content_revision = self.content_revision.saturating_add(1);
    }

    fn touch_structure(&mut self) {
        self.touch_content();
        self.structure_revision = self.structure_revision.saturating_add(1);
    }
}

/// Playback advancement mode for the active playlist cursor.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Mode {
    /// Stop after the final item.
    #[default]
    Sequential,
    /// Wrap to the first item after the final item.
    Loop,
}

#[derive(Clone, Copy)]
enum Advance {
    Start,
    Forward,
    Backward,
}

struct Cursor {
    playlist: PlaylistId,
    current: Option<ItemId>,
    position: usize,
    pending: Option<Advance>,
    failures: usize,
    current_removed: bool,
}

/// Errors returned when serializing or deserializing a playlist.
#[derive(Debug)]
pub enum PersistenceError {
    /// JSON encoding or decoding failed.
    Json(serde_json::Error),
    /// The persisted document used an unsupported format version.
    UnsupportedVersion(u32),
    /// The requested playlist id does not exist in this engine.
    UnknownPlaylist,
    /// The monotonic id counter overflowed.
    IdExhausted,
}

impl fmt::Display for PersistenceError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(output, "playlist JSON: {error}"),
            Self::UnsupportedVersion(version) => {
                write!(output, "unsupported playlist version {version}")
            }
            Self::UnknownPlaylist => output.write_str("unknown playlist"),
            Self::IdExhausted => output.write_str("playlist id space exhausted"),
        }
    }
}

impl Error for PersistenceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::UnsupportedVersion(_) | Self::UnknownPlaylist | Self::IdExhausted => None,
        }
    }
}

impl From<serde_json::Error> for PersistenceError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

#[derive(Deserialize)]
struct Document<P> {
    name: Option<String>,
    items: Vec<WireItem<P>>,
}

#[derive(Deserialize)]
struct DocumentVersion {
    version: u32,
}

#[derive(Deserialize)]
struct WireItem<P> {
    identity: String,
    subsong: u32,
    title: String,
    artist: String,
    duration_ms: u32,
    payload: P,
}

/// Ordered playlist storage and a passive playback cursor.
pub struct Engine<P> {
    playlists: Vec<Playlist<P>>,
    next_playlist_id: u64,
    next_item_id: u64,
    revision: u64,
    cursor: Option<Cursor>,
    mode: Mode,
}

impl<P> Default for Engine<P> {
    fn default() -> Self {
        Self {
            playlists: Vec::new(),
            next_playlist_id: 0,
            next_item_id: 0,
            revision: 0,
            cursor: None,
            mode: Mode::Sequential,
        }
    }
}

impl<P> Engine<P> {
    /// Creates an empty playlist engine.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonic counter incremented on every engine mutation.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Iterates over all stored playlists.
    pub fn playlists(&self) -> impl ExactSizeIterator<Item = &Playlist<P>> {
        self.playlists.iter()
    }

    /// Looks up a stored playlist by id.
    #[must_use]
    pub fn playlist(&self, id: PlaylistId) -> Option<&Playlist<P>> {
        self.playlists.iter().find(|playlist| playlist.id == id)
    }

    /// Looks up a stored item by playlist and item id.
    #[must_use]
    pub fn item(&self, playlist: PlaylistId, item: ItemId) -> Option<&Item<P>> {
        self.playlist(playlist)?.item(item)
    }

    /// Creates a new empty playlist, returning its id.
    pub fn create(&mut self, name: Option<String>) -> Option<PlaylistId> {
        let id = self.mint_playlist_id()?;
        self.playlists.push(Playlist {
            id,
            name,
            items: Vec::new(),
            content_revision: 0,
            structure_revision: 0,
            last_saved_revision: 0,
        });
        self.touch();
        Some(id)
    }

    /// Deletes a playlist by id, stopping playback if it was active.
    pub fn delete(&mut self, id: PlaylistId) -> bool {
        let Some(index) = self.playlist_index(id) else {
            return false;
        };
        if self.playing_playlist() == Some(id) {
            self.cursor = None;
        }
        self.playlists.remove(index);
        self.touch();
        true
    }

    /// Renames a playlist, returning `true` if the name changed.
    pub fn rename(&mut self, id: PlaylistId, name: Option<String>) -> bool {
        let Some(index) = self.playlist_index(id) else {
            return false;
        };
        if self.playlists[index].name == name {
            return false;
        }
        self.playlists[index].name = name;
        self.playlists[index].touch_structure();
        self.touch();
        true
    }

    /// Bumps structure revision without changing the playlist's dirty state.
    pub fn touch_structure_preserving_dirty(&mut self, id: PlaylistId) -> bool {
        let Some(index) = self.playlist_index(id) else {
            return false;
        };
        let was_dirty = self.playlists[index].is_dirty();
        self.playlists[index].touch_structure();
        if !was_dirty {
            self.playlists[index].last_saved_revision = self.playlists[index].content_revision;
        }
        self.touch();
        true
    }

    /// Appends a new item to a playlist, returning its minted id.
    pub fn append(&mut self, playlist: PlaylistId, spec: ItemSpec<P>) -> Option<ItemId> {
        let index = self.playlist_index(playlist)?;
        let id = self.mint_item_id()?;
        self.playlists[index].items.push(Item {
            id,
            identity: spec.identity,
            subsong: spec.subsong,
            title: spec.title,
            artist: spec.artist,
            duration_ms: spec.duration_ms,
            payload: spec.payload,
        });
        self.playlists[index].touch_content();
        self.touch();
        Some(id)
    }

    /// Mutates an existing item in place and bumps structure revision.
    pub fn edit_item(
        &mut self,
        playlist: PlaylistId,
        item: ItemId,
        edit: impl FnOnce(&mut Item<P>),
    ) -> bool {
        let Some(playlist_index) = self.playlist_index(playlist) else {
            return false;
        };
        let Some(item_index) = self.playlists[playlist_index].item_index(item) else {
            return false;
        };
        edit(&mut self.playlists[playlist_index].items[item_index]);
        self.playlists[playlist_index].touch_structure();
        self.touch();
        true
    }

    /// Removes an item from a playlist, adjusting any active cursor.
    pub fn remove_item(&mut self, playlist: PlaylistId, item: ItemId) -> bool {
        let Some(playlist_index) = self.playlist_index(playlist) else {
            return false;
        };
        let Some(item_index) = self.playlists[playlist_index].item_index(item) else {
            return false;
        };
        if let Some(cursor) = self.cursor.as_mut() {
            if cursor.playlist == playlist {
                if cursor.current == Some(item) {
                    cursor.position = item_index;
                    cursor.failures = 0;
                    cursor.current_removed = true;
                } else if item_index < cursor.position {
                    cursor.position -= 1;
                }
            }
        }
        self.playlists[playlist_index].items.remove(item_index);
        self.playlists[playlist_index].touch_structure();
        self.touch();
        true
    }

    /// Moves `item` to the front, or immediately after `after`.
    pub fn move_item(&mut self, playlist: PlaylistId, item: ItemId, after: Option<ItemId>) -> bool {
        if after == Some(item) {
            return false;
        }
        let Some(playlist_index) = self.playlist_index(playlist) else {
            return false;
        };
        let Some(from) = self.playlists[playlist_index].item_index(item) else {
            return false;
        };
        let destination = match after {
            Some(after) => {
                let Some(index) = self.playlists[playlist_index].item_index(after) else {
                    return false;
                };
                index + 1
            }
            None => 0,
        };
        let adjusted = if from < destination {
            destination - 1
        } else {
            destination
        };
        if adjusted == from {
            return false;
        }
        let moved = self.playlists[playlist_index].items.remove(from);
        self.playlists[playlist_index].items.insert(adjusted, moved);
        if let Some(cursor) = self.cursor.as_mut() {
            if cursor.playlist == playlist {
                if cursor.current_removed {
                    if from < cursor.position && cursor.position <= adjusted {
                        cursor.position -= 1;
                    } else if adjusted < cursor.position && cursor.position <= from {
                        cursor.position += 1;
                    }
                } else if cursor.position == from {
                    cursor.position = adjusted;
                } else if from < cursor.position && cursor.position <= adjusted {
                    cursor.position -= 1;
                } else if adjusted <= cursor.position && cursor.position < from {
                    cursor.position += 1;
                }
            }
        }
        self.playlists[playlist_index].touch_structure();
        self.touch();
        true
    }

    /// Marks the playlist's current content revision as saved.
    pub fn mark_saved(&mut self, id: PlaylistId) -> bool {
        let Some(index) = self.playlist_index(id) else {
            return false;
        };
        let revision = self.playlists[index].content_revision;
        self.mark_revision_saved(id, revision)
    }

    /// Records that the storage write for the contents at `revision` succeeded.
    ///
    /// A save may complete after the playlist has changed again. In that case
    /// only the serialized revision is acknowledged, leaving the newer
    /// contents dirty for the next save.
    pub fn mark_revision_saved(&mut self, id: PlaylistId, revision: u64) -> bool {
        let Some(index) = self.playlist_index(id) else {
            return false;
        };
        let playlist = &mut self.playlists[index];
        if revision > playlist.content_revision {
            return false;
        }
        playlist.last_saved_revision = playlist.last_saved_revision.max(revision);
        true
    }

    /// Starts playback on `playlist` from `from` (or the first item), resetting mode to sequential.
    pub fn start(&mut self, playlist: PlaylistId, from: Option<ItemId>) -> bool {
        let Some(stored) = self.playlist(playlist) else {
            return false;
        };
        if stored.items.is_empty() {
            return false;
        }
        let position = match from {
            Some(item) => {
                let Some(position) = stored.item_index(item) else {
                    return false;
                };
                position
            }
            None => 0,
        };
        if self.playing_playlist() != Some(playlist) {
            self.stop();
        }
        self.mode = Mode::Sequential;
        self.cursor = Some(Cursor {
            playlist,
            current: None,
            position,
            pending: Some(Advance::Start),
            failures: 0,
            current_removed: false,
        });
        true
    }

    /// Stops playback and drops the active playlist if it was anonymous.
    pub fn stop(&mut self) {
        let Some(cursor) = self.cursor.take() else {
            return;
        };
        if self
            .playlist(cursor.playlist)
            .is_some_and(Playlist::is_anonymous)
        {
            self.remove_playlist(cursor.playlist);
        }
    }

    /// Sets the playback advancement mode.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    /// Returns the current playback advancement mode.
    #[must_use]
    pub const fn mode(&self) -> Mode {
        self.mode
    }

    /// Reports whether a playback cursor is currently active.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.cursor.is_some()
    }

    /// Returns the id of the active playlist, if any.
    #[must_use]
    pub fn playing_playlist(&self) -> Option<PlaylistId> {
        self.cursor.as_ref().map(|cursor| cursor.playlist)
    }

    /// Returns the id of the currently playing item, if any.
    #[must_use]
    pub fn current_item_id(&self) -> Option<ItemId> {
        self.cursor.as_ref().and_then(|cursor| cursor.current)
    }

    /// Returns the currently playing item, if any.
    #[must_use]
    pub fn current(&self) -> Option<&Item<P>> {
        let cursor = self.cursor.as_ref()?;
        self.item(cursor.playlist, cursor.current?)
    }

    /// Pulls the item queued by `start`, transport, or a playback outcome.
    pub fn poll(&mut self) -> Option<&Item<P>> {
        let advance = self.cursor.as_ref()?.pending?;
        let Some((playlist_index, position)) = self.target_position(advance) else {
            self.stop();
            return None;
        };
        let item = self.playlists[playlist_index].items[position].id;
        let Some(cursor) = self.cursor.as_mut() else {
            unreachable!("a validated playback target has a cursor");
        };
        cursor.pending = None;
        cursor.current = Some(item);
        cursor.position = position;
        cursor.current_removed = false;
        Some(&self.playlists[playlist_index].items[position])
    }

    /// Queues advancement after the current item finishes normally.
    pub fn on_finished(&mut self) {
        let Some(cursor) = self.cursor.as_mut() else {
            return;
        };
        if cursor.current.is_some() && cursor.pending.is_none() {
            cursor.failures = 0;
            cursor.pending = Some(Advance::Forward);
        }
    }

    /// Queues advancement after the current item fails, stopping on a full-loop failure.
    pub fn on_failed(&mut self) {
        let Some(cursor) = self.cursor.as_mut() else {
            return;
        };
        if cursor.current.is_none() || cursor.pending.is_some() {
            return;
        }
        if cursor.current_removed {
            cursor.failures = 0;
            cursor.pending = Some(Advance::Forward);
            return;
        }
        cursor.failures = cursor.failures.saturating_add(1);
        let playlist = cursor.playlist;
        let failures = cursor.failures;
        let item_count = self
            .playlist(playlist)
            .map_or(0, |stored| stored.items.len());
        if self.mode == Mode::Loop && failures >= item_count {
            self.stop();
        } else if let Some(cursor) = self.cursor.as_mut() {
            cursor.pending = Some(Advance::Forward);
        }
    }

    /// Queues advancement to the next item.
    pub fn next(&mut self) {
        let Some(cursor) = self.cursor.as_mut() else {
            return;
        };
        if cursor.current.is_some() && cursor.pending.is_none() {
            cursor.failures = 0;
            cursor.pending = Some(Advance::Forward);
        }
    }

    /// Queues movement to the previous item if one exists.
    pub fn previous(&mut self) {
        if self.previous_position().is_none() {
            return;
        }
        if let Some(cursor) = self.cursor.as_mut() {
            if cursor.pending.is_none() {
                cursor.failures = 0;
                cursor.pending = Some(Advance::Backward);
            }
        }
    }

    /// Peeks at the next item that would play without advancing the cursor.
    #[must_use]
    pub fn peek_next(&self) -> Option<&Item<P>> {
        let position = self.forward_position()?;
        let playlist = self.cursor.as_ref()?.playlist;
        self.playlist(playlist)?.items.get(position)
    }

    fn target_position(&self, advance: Advance) -> Option<(usize, usize)> {
        let cursor = self.cursor.as_ref()?;
        let playlist_index = self.playlist_index(cursor.playlist)?;
        let playlist = &self.playlists[playlist_index];
        let position = match advance {
            Advance::Start => (cursor.position < playlist.items.len()).then_some(cursor.position),
            Advance::Forward => self.forward_position(),
            Advance::Backward => self.previous_position(),
        }?;
        Some((playlist_index, position))
    }

    fn forward_position(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        let playlist = self.playlist(cursor.playlist)?;
        if playlist.items.is_empty() {
            return None;
        }
        let next = cursor
            .current
            .and_then(|current| playlist.item_index(current))
            .map_or(cursor.position, |position| position + 1);
        if next < playlist.items.len() {
            Some(next)
        } else if self.mode == Mode::Loop {
            Some(0)
        } else {
            None
        }
    }

    fn previous_position(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        let playlist = self.playlist(cursor.playlist)?;
        let position = cursor
            .current
            .and_then(|current| playlist.item_index(current))
            .unwrap_or(cursor.position);
        position
            .checked_sub(1)
            .filter(|&previous| previous < playlist.items.len())
    }

    fn playlist_index(&self, id: PlaylistId) -> Option<usize> {
        self.playlists.iter().position(|playlist| playlist.id == id)
    }

    fn mint_playlist_id(&mut self) -> Option<PlaylistId> {
        self.next_playlist_id = self.next_playlist_id.checked_add(1)?;
        Some(PlaylistId(self.next_playlist_id))
    }

    fn mint_item_id(&mut self) -> Option<ItemId> {
        self.next_item_id = self.next_item_id.checked_add(1)?;
        Some(ItemId(self.next_item_id))
    }

    fn remove_playlist(&mut self, id: PlaylistId) {
        if let Some(index) = self.playlist_index(id) {
            self.playlists.remove(index);
            self.touch();
        }
    }

    fn touch(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }
}

#[derive(Serialize)]
struct DocumentRef<'a, P> {
    version: u32,
    name: &'a Option<String>,
    items: &'a [Item<P>],
}

impl<P: Serialize> Engine<P> {
    /// Serializes a playlist using the current persistence format.
    ///
    /// # Errors
    ///
    /// Returns [`PersistenceError::UnknownPlaylist`] when `id` is not stored
    /// in this engine, or [`PersistenceError::Json`] when an item payload
    /// cannot be serialized as JSON.
    pub fn to_bytes(&self, id: PlaylistId) -> Result<Vec<u8>, PersistenceError> {
        let playlist = self.playlist(id).ok_or(PersistenceError::UnknownPlaylist)?;
        Ok(serde_json::to_vec_pretty(&DocumentRef {
            version: FORMAT_VERSION,
            name: &playlist.name,
            items: &playlist.items,
        })?)
    }
}

impl<P: DeserializeOwned> Engine<P> {
    /// Loads a playlist from the current persistence format.
    ///
    /// # Errors
    ///
    /// Returns [`PersistenceError::Json`] for malformed or incompatible JSON,
    /// [`PersistenceError::UnsupportedVersion`] for an unknown format version,
    /// or [`PersistenceError::IdExhausted`] when stable ids cannot be minted
    /// for the loaded playlist and its items.
    pub fn from_bytes(&mut self, bytes: &[u8]) -> Result<PlaylistId, PersistenceError> {
        let version: DocumentVersion = serde_json::from_slice(bytes)?;
        if version.version != FORMAT_VERSION {
            return Err(PersistenceError::UnsupportedVersion(version.version));
        }
        let document: Document<P> = serde_json::from_slice(bytes)?;
        let next_playlist_id = self
            .next_playlist_id
            .checked_add(1)
            .ok_or(PersistenceError::IdExhausted)?;
        let item_count =
            u64::try_from(document.items.len()).map_err(|_| PersistenceError::IdExhausted)?;
        let final_item_id = self
            .next_item_id
            .checked_add(item_count)
            .ok_or(PersistenceError::IdExhausted)?;
        let mut item_id = self.next_item_id;
        let items = document
            .items
            .into_iter()
            .map(|item| {
                item_id += 1;
                Item {
                    id: ItemId(item_id),
                    identity: item.identity,
                    subsong: item.subsong,
                    title: item.title,
                    artist: item.artist,
                    duration_ms: item.duration_ms,
                    payload: item.payload,
                }
            })
            .collect();
        self.next_playlist_id = next_playlist_id;
        self.next_item_id = final_item_id;
        let id = PlaylistId(next_playlist_id);
        self.playlists.push(Playlist {
            id,
            name: document.name,
            items,
            content_revision: 0,
            structure_revision: 0,
            last_saved_revision: 0,
        });
        self.touch();
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
    struct Payload {
        source: String,
        #[serde(skip)]
        transient: u32,
    }

    fn spec(identity: &str) -> ItemSpec<Payload> {
        ItemSpec {
            identity: identity.to_string(),
            subsong: 3,
            title: format!("Title {identity}"),
            artist: "Artist".to_string(),
            duration_ms: 4_200,
            payload: Payload {
                source: format!("source-{identity}"),
                transient: 7,
            },
        }
    }

    fn playlist(engine: &mut Engine<Payload>, name: Option<&str>) -> PlaylistId {
        match engine.create(name.map(str::to_string)) {
            Some(id) => id,
            None => panic!("playlist id"),
        }
    }

    fn append(engine: &mut Engine<Payload>, playlist: PlaylistId, identity: &str) -> ItemId {
        match engine.append(playlist, spec(identity)) {
            Some(id) => id,
            None => panic!("item id"),
        }
    }

    fn polled_identity(engine: &mut Engine<Payload>) -> Option<String> {
        engine.poll().map(|item| item.identity.clone())
    }

    #[test]
    fn item_ids_are_monotonic_stable_and_never_reused() {
        let mut engine = Engine::new();
        let first_playlist = playlist(&mut engine, Some("first"));
        let first = append(&mut engine, first_playlist, "a");
        let second = append(&mut engine, first_playlist, "b");
        assert!(engine.move_item(first_playlist, first, Some(second)));
        assert_eq!(
            engine.item(first_playlist, first).map(Item::id),
            Some(first)
        );
        assert!(engine.remove_item(first_playlist, first));

        let other_playlist = playlist(&mut engine, Some("other"));
        let third = append(&mut engine, other_playlist, "c");
        assert!(first.get() < second.get() && second.get() < third.get());
    }

    #[test]
    fn revisions_keep_append_on_the_fast_path_and_dirty_tracks_save() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("revisions"));
        let initial = match engine.playlist(id) {
            Some(playlist) => (playlist.content_revision(), playlist.structure_revision()),
            None => panic!("playlist"),
        };
        let item = append(&mut engine, id, "a");
        let appended = match engine.playlist(id) {
            Some(playlist) => {
                assert!(playlist.is_dirty());
                (playlist.content_revision(), playlist.structure_revision())
            }
            None => panic!("playlist"),
        };
        assert_ne!(appended.0, initial.0);
        assert_eq!(appended.1, initial.1);
        assert!(engine.mark_saved(id));
        assert!(engine
            .playlist(id)
            .is_some_and(|playlist| !playlist.is_dirty()));

        assert!(engine.edit_item(id, item, |item| item.title = "Changed".to_string()));
        let edited = match engine.playlist(id) {
            Some(playlist) => (playlist.content_revision(), playlist.structure_revision()),
            None => panic!("playlist"),
        };
        assert_ne!(edited.0, appended.0);
        assert_ne!(edited.1, appended.1);
        assert!(engine.playlist(id).is_some_and(Playlist::is_dirty));

        let second = append(&mut engine, id, "b");
        let before_move = match engine.playlist(id) {
            Some(playlist) => playlist.structure_revision(),
            None => panic!("playlist"),
        };
        assert!(engine.move_item(id, second, None));
        let after_move = match engine.playlist(id) {
            Some(playlist) => playlist.structure_revision(),
            None => panic!("playlist"),
        };
        assert_ne!(after_move, before_move);
        assert!(engine.remove_item(id, second));
        assert_ne!(
            engine.playlist(id).map(Playlist::structure_revision),
            Some(after_move)
        );
    }

    #[test]
    fn acknowledging_an_older_revision_keeps_newer_contents_dirty() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("revisions"));
        append(&mut engine, id, "serialized");
        let serialized_revision = engine.playlist(id).map_or(0, Playlist::content_revision);

        append(&mut engine, id, "newer");
        assert!(engine.mark_revision_saved(id, serialized_revision));

        let Some(playlist) = engine.playlist(id) else {
            panic!("playlist");
        };
        assert_eq!(playlist.last_saved_revision(), serialized_revision);
        assert!(playlist.is_dirty());
    }

    #[test]
    fn rename_updates_revisions_and_dirty_state_only_when_changed() {
        let mut engine = Engine::<Payload>::new();
        let id = playlist(&mut engine, Some("before"));
        let before = match engine.playlist(id) {
            Some(playlist) => (playlist.content_revision(), playlist.structure_revision()),
            None => panic!("playlist"),
        };

        assert!(engine.rename(id, Some("after".to_string())));
        let renamed = match engine.playlist(id) {
            Some(playlist) => {
                assert_eq!(playlist.name(), Some("after"));
                assert!(playlist.is_dirty());
                (playlist.content_revision(), playlist.structure_revision())
            }
            None => panic!("playlist"),
        };
        assert_ne!(renamed.0, before.0);
        assert_ne!(renamed.1, before.1);

        assert!(!engine.rename(id, Some("after".to_string())));
        assert_eq!(
            engine
                .playlist(id)
                .map(|playlist| (playlist.content_revision(), playlist.structure_revision())),
            Some(renamed)
        );
    }

    #[test]
    fn sequential_and_loop_are_pull_driven_and_start_resets_mode() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("play"));
        append(&mut engine, id, "a");
        append(&mut engine, id, "b");
        assert!(engine.start(id, None));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));
        assert!(engine.poll().is_none());
        assert_eq!(
            engine.peek_next().map(|item| item.identity.as_str()),
            Some("b")
        );
        engine.on_finished();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        engine.set_mode(Mode::Loop);
        engine.on_finished();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));

        assert!(engine.start(id, None));
        assert_eq!(engine.mode(), Mode::Sequential);
    }

    #[test]
    fn failed_items_advance_and_a_failed_loop_cycle_stops() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("failures"));
        append(&mut engine, id, "a");
        append(&mut engine, id, "b");
        assert!(engine.start(id, None));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));
        engine.on_failed();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        engine.on_failed();
        assert!(engine.poll().is_none());
        assert!(!engine.is_playing());

        assert!(engine.start(id, None));
        engine.set_mode(Mode::Loop);
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));
        engine.on_failed();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        engine.on_failed();
        assert!(!engine.is_playing());
        assert!(engine.poll().is_none());
    }

    #[test]
    fn removed_failed_item_does_not_count_against_the_remaining_loop() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("removed failure"));
        let first = append(&mut engine, id, "a");
        append(&mut engine, id, "b");
        assert!(engine.start(id, None));
        engine.set_mode(Mode::Loop);
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));

        assert!(engine.remove_item(id, first));
        engine.on_failed();
        assert!(engine.is_playing());
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        engine.on_failed();
        assert!(!engine.is_playing());
    }

    #[test]
    fn removing_current_advances_to_its_successor_by_position() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("remove"));
        let first = append(&mut engine, id, "a");
        append(&mut engine, id, "b");
        append(&mut engine, id, "c");
        assert!(engine.start(id, Some(first)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));
        assert!(engine.remove_item(id, first));
        assert!(engine.current().is_none());
        engine.on_finished();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
    }

    #[test]
    fn deleting_the_playing_playlist_stops() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("delete"));
        append(&mut engine, id, "a");
        assert!(engine.start(id, None));
        assert!(engine.delete(id));
        assert!(!engine.is_playing());
        assert!(engine.playlist(id).is_none());
        assert!(engine.poll().is_none());
    }

    #[test]
    fn stopping_auto_deletes_anonymous_playlists_only() {
        let mut engine = Engine::new();
        let anonymous = playlist(&mut engine, None);
        append(&mut engine, anonymous, "anonymous");
        assert!(engine.start(anonymous, None));
        engine.stop();
        assert!(engine.playlist(anonymous).is_none());

        let named = playlist(&mut engine, Some("named"));
        append(&mut engine, named, "named");
        assert!(engine.start(named, None));
        engine.stop();
        assert!(engine.playlist(named).is_some());
    }

    #[test]
    fn removing_items_after_current_removal_keeps_previous_in_bounds() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("oob"));
        let first = append(&mut engine, id, "a");
        let second = append(&mut engine, id, "b");
        let third = append(&mut engine, id, "c");

        assert!(engine.start(id, Some(third)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("c"));
        assert!(engine.remove_item(id, third));
        assert!(engine.remove_item(id, second));
        engine.previous();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));

        assert!(engine.remove_item(id, first));
        engine.previous();
        assert!(engine.poll().is_none());
    }

    #[test]
    fn pending_start_and_removed_cursor_track_removes_and_moves() {
        let mut engine = Engine::new();

        let pending = playlist(&mut engine, Some("pending"));
        let first_pending = append(&mut engine, pending, "a");
        append(&mut engine, pending, "b");
        let last_pending = append(&mut engine, pending, "c");
        assert!(engine.start(pending, Some(last_pending)));
        assert!(engine.remove_item(pending, first_pending));
        assert!(engine.move_item(pending, last_pending, None));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("c"));

        let move_to_front = playlist(&mut engine, Some("gap-front"));
        append(&mut engine, move_to_front, "a");
        let mid_item = append(&mut engine, move_to_front, "b");
        let tail_item = append(&mut engine, move_to_front, "c");
        assert!(engine.start(move_to_front, Some(mid_item)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        assert!(engine.remove_item(move_to_front, mid_item));
        assert!(engine.move_item(move_to_front, tail_item, None));
        engine.on_finished();
        assert!(engine.poll().is_none());

        let move_successor = playlist(&mut engine, Some("gap-successor"));
        append(&mut engine, move_successor, "a");
        let second = append(&mut engine, move_successor, "b");
        let third = append(&mut engine, move_successor, "c");
        let fourth = append(&mut engine, move_successor, "d");
        assert!(engine.start(move_successor, Some(second)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        assert!(engine.remove_item(move_successor, second));
        assert!(engine.move_item(move_successor, third, Some(fourth)));
        engine.on_finished();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("d"));

        let move_into_gap = playlist(&mut engine, Some("gap-insert"));
        let first_gap = append(&mut engine, move_into_gap, "a");
        let second_gap = append(&mut engine, move_into_gap, "b");
        append(&mut engine, move_into_gap, "c");
        let fourth_gap = append(&mut engine, move_into_gap, "d");
        assert!(engine.start(move_into_gap, Some(second_gap)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        assert!(engine.remove_item(move_into_gap, second_gap));
        assert!(engine.move_item(move_into_gap, fourth_gap, Some(first_gap)));
        engine.on_finished();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("d"));

        let move_past_gap = playlist(&mut engine, Some("gap-cross"));
        let cross_a = append(&mut engine, move_past_gap, "a");
        let cross_b = append(&mut engine, move_past_gap, "b");
        append(&mut engine, move_past_gap, "c");
        let cross_d = append(&mut engine, move_past_gap, "d");
        assert!(engine.start(move_past_gap, Some(cross_b)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        assert!(engine.remove_item(move_past_gap, cross_b));
        assert!(engine.move_item(move_past_gap, cross_a, Some(cross_d)));
        engine.on_finished();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("c"));

        let move_before_gap = playlist(&mut engine, Some("gap-before-tie"));
        let tie_a = append(&mut engine, move_before_gap, "a");
        let tie_x = append(&mut engine, move_before_gap, "x");
        let tie_b = append(&mut engine, move_before_gap, "b");
        append(&mut engine, move_before_gap, "c");
        assert!(engine.start(move_before_gap, Some(tie_b)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        assert!(engine.remove_item(move_before_gap, tie_b));
        assert!(engine.move_item(move_before_gap, tie_a, Some(tie_x)));
        engine.on_finished();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("c"));

        let move_at_end = playlist(&mut engine, Some("gap-end"));
        let a = append(&mut engine, move_at_end, "a");
        let b = append(&mut engine, move_at_end, "b");
        let c = append(&mut engine, move_at_end, "c");
        assert!(engine.start(move_at_end, Some(c)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("c"));
        assert!(engine.remove_item(move_at_end, c));
        assert!(engine.move_item(move_at_end, a, Some(b)));
        engine.previous();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));
        engine.on_finished();
        assert!(engine.poll().is_none());
    }

    #[test]
    fn restarting_or_invalid_start_preserves_active_anonymous_playlist() {
        let mut engine = Engine::new();
        let anonymous = playlist(&mut engine, None);
        let first = append(&mut engine, anonymous, "a");
        let second = append(&mut engine, anonymous, "b");
        let empty = playlist(&mut engine, Some("empty"));
        let other = playlist(&mut engine, Some("other"));
        let other_item = append(&mut engine, other, "x");

        assert!(engine.start(anonymous, Some(first)));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));
        engine.set_mode(Mode::Loop);

        assert!(!engine.start(PlaylistId::from_raw(999), None));
        assert!(!engine.start(empty, None));
        assert!(!engine.start(anonymous, Some(other_item)));
        assert_eq!(engine.playing_playlist(), Some(anonymous));
        assert_eq!(engine.current_item_id(), Some(first));
        assert_eq!(engine.mode(), Mode::Loop);
        assert!(engine.playlist(anonymous).is_some());

        assert!(engine.start(anonymous, Some(second)));
        assert!(engine.playlist(anonymous).is_some());
        assert_eq!(engine.mode(), Mode::Sequential);
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));

        assert!(engine.start(other, Some(other_item)));
        assert!(engine.playlist(anonymous).is_none());
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("x"));
    }

    #[test]
    fn transport_and_removed_positions_are_deterministic() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("transport"));
        let first = append(&mut engine, id, "a");
        append(&mut engine, id, "b");
        append(&mut engine, id, "c");
        assert!(engine.start(id, None));
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));
        engine.previous();
        assert!(engine.poll().is_none());
        engine.next();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("b"));
        engine.previous();
        assert_eq!(polled_identity(&mut engine).as_deref(), Some("a"));
        assert_eq!(engine.current_item_id(), Some(first));
    }

    #[test]
    fn v2_json_round_trips_vocabulary_and_nested_payload() {
        let mut engine = Engine::new();
        let id = playlist(&mut engine, Some("saved"));
        let original = append(&mut engine, id, "song");
        let bytes = match engine.to_bytes(id) {
            Ok(bytes) => bytes,
            Err(error) => panic!("serialize: {error}"),
        };
        let value: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => panic!("json: {error}"),
        };
        assert_eq!(value["version"], 2);
        assert_eq!(value["name"], "saved");
        assert_eq!(value["items"][0]["identity"], "song");
        assert_eq!(value["items"][0]["subsong"], 3);
        assert_eq!(value["items"][0]["title"], "Title song");
        assert_eq!(value["items"][0]["artist"], "Artist");
        assert_eq!(value["items"][0]["duration_ms"], 4_200);
        assert_eq!(value["items"][0]["payload"]["source"], "source-song");
        assert!(value["items"][0]["payload"].get("transient").is_none());
        assert!(value["items"][0].get("id").is_none());

        let loaded_id = match engine.from_bytes(&bytes) {
            Ok(id) => id,
            Err(error) => panic!("deserialize: {error}"),
        };
        let Some(item) = engine
            .playlist(loaded_id)
            .and_then(|playlist| playlist.items().first())
        else {
            panic!("loaded item");
        };
        assert_eq!(
            engine.playlist(loaded_id).and_then(Playlist::name),
            Some("saved")
        );
        assert_eq!(item.identity, "song");
        assert_eq!(item.title, "Title song");
        assert_eq!(item.artist, "Artist");
        assert_eq!(item.payload.source, "source-song");
        assert_eq!(item.payload.transient, 0);
        assert_ne!(item.id(), original);
        assert!(engine
            .playlist(loaded_id)
            .is_some_and(|playlist| !playlist.is_dirty()));
    }

    #[test]
    fn unsupported_json_version_is_rejected_without_mutation() {
        let mut engine = Engine::<Payload>::new();
        let result = engine.from_bytes(br#"{"version":1,"name":"old","items":[]}"#);
        assert!(matches!(
            result,
            Err(PersistenceError::UnsupportedVersion(1))
        ));
        let Err(error) = engine.from_bytes(b"not json") else {
            panic!("invalid JSON loaded");
        };
        assert!(matches!(error, PersistenceError::Json(_)));
        assert!(std::error::Error::source(&error).is_some());
        assert_eq!(engine.playlists().len(), 0);
        assert_eq!(engine.revision(), 0);
    }

    #[test]
    fn serializing_an_unknown_playlist_reports_the_specific_error() {
        let mut engine = Engine::<Payload>::new();
        let id = playlist(&mut engine, Some("deleted"));
        assert!(engine.delete(id));
        assert!(matches!(
            engine.to_bytes(id),
            Err(PersistenceError::UnknownPlaylist)
        ));
    }
}
