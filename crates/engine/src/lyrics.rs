//! Тексты песен из LRCLIB (открытый API, синхронизированные тексты).

use anyhow::Result;
use serde::Deserialize;
use sp_proto::{LyricLine, Lyrics, Track};

const UA: &str = concat!("sp-rs/", env!("CARGO_PKG_VERSION"));

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrcRecord {
    #[serde(default)]
    synced_lyrics: Option<String>,
    #[serde(default)]
    plain_lyrics: Option<String>,
    #[serde(default)]
    instrumental: bool,
}

pub async fn fetch(http: &reqwest::Client, t: &Track) -> Result<Option<Lyrics>> {
    let artist = t.artists.first().cloned().unwrap_or_default();
    let resp = http
        .get("https://lrclib.net/api/get")
        .header("user-agent", UA)
        .query(&[
            ("track_name", t.name.as_str()),
            ("artist_name", artist.as_str()),
            ("album_name", t.album.as_str()),
            ("duration", &(t.duration_ms / 1000).to_string()),
        ])
        .send()
        .await?;
    let record: Option<LrcRecord> = if resp.status().is_success() {
        resp.json().await.ok()
    } else {
        // точного совпадения нет — ищем по названию и артисту
        let list: Vec<LrcRecord> = http
            .get("https://lrclib.net/api/search")
            .header("user-agent", UA)
            .query(&[
                ("track_name", t.name.as_str()),
                ("artist_name", artist.as_str()),
            ])
            .send()
            .await?
            .json()
            .await
            .unwrap_or_default();
        let mut list = list.into_iter();
        let first_synced = list.by_ref().find(|r| r.synced_lyrics.is_some());
        first_synced
    };
    Ok(record.and_then(|r| {
        if r.instrumental {
            return Some(Lyrics {
                track_uri: t.uri.clone(),
                synced: vec![],
                plain: Some("♪ инструментал ♪".into()),
            });
        }
        let synced = r
            .synced_lyrics
            .as_deref()
            .map(parse_lrc)
            .unwrap_or_default();
        if synced.is_empty() && r.plain_lyrics.is_none() {
            return None;
        }
        Some(Lyrics {
            track_uri: t.uri.clone(),
            synced,
            plain: r.plain_lyrics,
        })
    }))
}

/// Разбирает LRC: `[mm:ss.xx] текст`, в строке может быть несколько меток.
pub fn parse_lrc(src: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    for line in src.lines() {
        let mut rest = line.trim();
        let mut stamps = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            if let Some(ms) = parse_stamp(&stripped[..end]) {
                stamps.push(ms);
            }
            rest = &stripped[end + 1..];
        }
        let text = rest.trim().to_string();
        for ms in stamps {
            out.push(LyricLine {
                ms,
                text: text.clone(),
            });
        }
    }
    out.sort_by_key(|l| l.ms);
    out
}

fn parse_stamp(s: &str) -> Option<u32> {
    let (m, rest) = s.split_once(':')?;
    let m: u32 = m.trim().parse().ok()?;
    let secs: f64 = rest.trim().parse().ok()?;
    Some(m * 60_000 + (secs * 1000.0).round() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc() {
        let l = parse_lrc("[ar:x]\n[00:12.50] hello\n[01:02.00][00:05.00]chorus\n[00:20.00]");
        let v: Vec<(u32, &str)> = l.iter().map(|l| (l.ms, l.text.as_str())).collect();
        assert_eq!(
            v,
            [
                (5000, "chorus"),
                (12500, "hello"),
                (20000, ""),
                (62000, "chorus")
            ]
        );
    }
}
