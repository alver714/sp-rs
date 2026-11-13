//! Метаданные через librespot (spclient): работает для любых плейлистов,
//! включая чужие и алгоритмические, без ограничений Web API.

use futures::StreamExt;
use librespot_core::{FileId, Session, SpotifyUri};
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_metadata::image::{ImageSize, Images};
use librespot_metadata::{Album, Artist, Metadata, Playlist, Track as LTrack};
use sp_proto::Track;

use anyhow::{Result, anyhow};

pub fn image_url(id: &FileId) -> Option<String> {
    id.to_base16()
        .ok()
        .map(|hex| format!("https://i.scdn.co/image/{hex}"))
}

/// (обычная ~300px, маленькая ~64px)
pub fn covers(images: &Images) -> (Option<String>, Option<String>) {
    let find = |size: ImageSize| {
        images
            .iter()
            .find(|i| i.size == size)
            .and_then(|i| image_url(&i.id))
    };
    let default = find(ImageSize::DEFAULT);
    let small = find(ImageSize::SMALL);
    let any = images.first().and_then(|i| image_url(&i.id));
    (default.clone().or(any.clone()), small.or(default).or(any))
}

pub fn convert_track(t: &LTrack) -> Track {
    let (cover, cover_small) = covers(&t.album.covers);
    Track {
        uri: t.id.to_uri().unwrap_or_default(),
        name: t.name.clone(),
        artists: t.artists.iter().map(|a| a.name.clone()).collect(),
        album: t.album.name.clone(),
        album_uri: t.album.id.to_uri().ok(),
        duration_ms: t.duration.max(0) as u32,
        cover,
        cover_small,
    }
}

/// Данные о треке из события плеера TrackChanged.
pub fn from_audio_item(item: &AudioItem) -> Track {
    let mut sorted = item.covers.clone();
    sorted.sort_by_key(|c| c.width);
    let small = sorted.first().map(|c| c.url.clone());
    let cover = sorted
        .iter()
        .find(|c| c.width >= 250)
        .or(sorted.last())
        .map(|c| c.url.clone());
    let (artists, album) = match &item.unique_fields {
        UniqueFields::Track { artists, album, .. } => (
            artists.iter().map(|a| a.name.clone()).collect(),
            album.clone(),
        ),
        UniqueFields::Episode { show_name, .. } => (vec![show_name.clone()], String::new()),
        UniqueFields::Local { artists, album, .. } => (
            artists.clone().into_iter().collect(),
            album.clone().unwrap_or_default(),
        ),
    };
    Track {
        uri: item.uri.clone(),
        name: item.name.clone(),
        artists,
        album,
        album_uri: None,
        duration_ms: item.duration_ms,
        cover,
        cover_small: small,
    }
}

/// Загружает треки параллельно, сохраняя порядок. Недоступные пропускает.
pub async fn tracks(session: &Session, uris: Vec<SpotifyUri>) -> Vec<Track> {
    futures::stream::iter(
        uris.into_iter()
            .filter(|u| matches!(u, SpotifyUri::Track { .. })),
    )
    .map(|uri| {
        let session = session.clone();
        async move {
            LTrack::get(&session, &uri)
                .await
                .ok()
                .map(|t| convert_track(&t))
        }
    })
    .buffered(24)
    .filter_map(|t| async move { t })
    .collect()
    .await
}

pub async fn playlist(session: &Session, uri: &SpotifyUri) -> Result<(String, Vec<Track>)> {
    let pl = Playlist::get(session, uri)
        .await
        .map_err(|e| anyhow!("плейлист: {e}"))?;
    let ids: Vec<SpotifyUri> = pl.tracks().cloned().collect();
    let name = pl.name().to_string();
    Ok((name, tracks(session, ids).await))
}

pub async fn artist_top(session: &Session, uri: &SpotifyUri) -> Result<(String, Vec<Track>)> {
    let artist = Artist::get(session, uri)
        .await
        .map_err(|e| anyhow!("артист: {e}"))?;
    let top = artist.top_tracks.for_country(&session.country());
    Ok((artist.name.clone(), tracks(session, top.0).await))
}

pub async fn album(session: &Session, uri: &SpotifyUri) -> Result<(String, Vec<Track>)> {
    let album = Album::get(session, uri)
        .await
        .map_err(|e| anyhow!("альбом: {e}"))?;
    let ids: Vec<SpotifyUri> = album.tracks().cloned().collect();
    Ok((album.name.clone(), tracks(session, ids).await))
}

pub async fn track(session: &Session, uri: &SpotifyUri) -> Result<Track> {
    let t = LTrack::get(session, uri)
        .await
        .map_err(|e| anyhow!("трек: {e}"))?;
    Ok(convert_track(&t))
}
