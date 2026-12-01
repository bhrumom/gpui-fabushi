//! `app.bsky.bookmark.*` private post bookmark schemas.

use serde::{Deserialize, Serialize};

use crate::cid::CidV1;
use crate::lexicon::app_bsky::feed::{BlockedPost, NotFoundPost, PostView};
use crate::lexicon::com_atproto::repo::StrongRef;
use crate::syntax::{AtUri, Datetime};

/// Stored bookmark reference (`app.bsky.bookmark.defs#bookmark`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bookmark {
    pub subject: StrongRef,
}

/// Hydrated bookmarked item union inside `BookmarkView`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "$type")]
pub enum BookmarkItem {
    #[serde(rename = "app.bsky.feed.defs#postView")]
    PostView(Box<PostView>),
    #[serde(rename = "app.bsky.feed.defs#notFoundPost")]
    NotFoundPost(NotFoundPost),
    #[serde(rename = "app.bsky.feed.defs#blockedPost")]
    BlockedPost(BlockedPost),
}

/// Hydrated bookmark view (`app.bsky.bookmark.defs#bookmarkView`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkView {
    pub subject: StrongRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Datetime>,
    pub item: BookmarkItem,
}

/// Input of `app.bsky.bookmark.createBookmark`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBookmarkInput {
    pub uri: AtUri,
    #[serde(with = "crate::cid::cid_as_string")]
    pub cid: CidV1,
}

/// Input of `app.bsky.bookmark.deleteBookmark`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteBookmarkInput {
    pub uri: AtUri,
}

/// Output of `app.bsky.bookmark.getBookmarks`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetBookmarksOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub bookmarks: Vec<BookmarkView>,
}
