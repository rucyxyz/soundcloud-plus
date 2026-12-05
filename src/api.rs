use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;

pub const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36";
const API: &str = "https://api-v2.soundcloud.com";
pub type R<T> = Result<T, String>;
fn e<E: ToString>(x: E) -> String { x.to_string() }

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Track {
    pub id: u64, pub title: String, pub artist: String, pub artist_id: u64, pub art: String,
    pub dur: f32, pub url: String, pub wave: String, pub plays: u64, pub likes: u64,
    #[serde(skip)] pub tr: Vec<(String, String, String)>,
    #[serde(skip)] pub auth: String,
}
#[derive(Clone)] pub struct User { pub id: u64, pub name: String, pub art: String, pub followers: u64 }
#[derive(Clone)] pub struct Playlist { pub id: u64, pub title: String, pub user: String, pub art: String, pub n: u64 }
#[derive(Clone)] pub struct Comment { pub body: String, pub user: String, pub at: f32 }

pub fn text(u: &str) -> R<String> {
    ureq::get(u).set("User-Agent", UA).call().map_err(e)?.into_string().map_err(e)
}

pub fn client_id() -> R<String> {
    let html = text("https://soundcloud.com")?;
    let mut urls: Vec<&str> = html.split("<script crossorigin src=\"").skip(1)
        .filter_map(|s| s.split('"').next()).collect();
    urls.reverse();
    for u in urls {
        if let Ok(js) = text(u) {
            if let Some(i) = js.find("client_id:\"") {
                let r = &js[i + 11..];
                if let Some(j) = r.find('"') { if j == 32 { return Ok(r[..j].into()); } }
            }
        }
    }
    Err("client_id を取得できませんでした".into())
}

pub fn api(cid: &str, tok: &str, path: &str, q: &[(&str, &str)]) -> R<Value> {
    let mut r = ureq::get(&format!("{API}{path}")).set("User-Agent", UA).query("client_id", cid);
    for (k, v) in q { r = r.query(k, v); }
    if !tok.is_empty() { r = r.set("Authorization", &format!("OAuth {tok}")); }
    r.call().map_err(e)?.into_json().map_err(e)
}

pub fn track(t: &Value) -> Option<Track> {
    let t = if t["track"].is_object() { &t["track"] } else { t };
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    Some(Track {
        id: t["id"].as_u64()?, title: t["title"].as_str()?.into(),
        artist: s(&t["user"]["username"]), artist_id: t["user"]["id"].as_u64().unwrap_or(0),
        art: t["artwork_url"].as_str().or(t["user"]["avatar_url"].as_str()).unwrap_or("").replace("-large", "-t500x500"),
        dur: t["duration"].as_f64().unwrap_or(0.0) as f32 / 1000.0,
        url: s(&t["permalink_url"]), wave: s(&t["waveform_url"]),
        plays: t["playback_count"].as_u64().unwrap_or(0), likes: t["likes_count"].as_u64().unwrap_or(0),
        tr: t["media"]["transcodings"].as_array().map(|a| a.iter().filter_map(|x| Some((
            x["url"].as_str()?.to_string(), x["format"]["protocol"].as_str()?.to_string(),
            x["format"]["mime_type"].as_str()?.to_string()))).collect()).unwrap_or_default(),
        auth: s(&t["track_authorization"]),
    })
}
pub fn tracks(j: &Value) -> Vec<Track> {
    j["collection"].as_array().map(|a| a.iter().filter_map(track).collect()).unwrap_or_default()
}

pub fn search_tracks(c: &str, t: &str, q: &str) -> R<Vec<Track>> {
    Ok(tracks(&api(c, t, "/search/tracks", &[("q", q), ("limit", "40")])?))
}
pub fn search_users(c: &str, t: &str, q: &str) -> R<Vec<User>> {
    let j = api(c, t, "/search/users", &[("q", q), ("limit", "30")])?;
    Ok(j["collection"].as_array().map(|a| a.iter().filter_map(|u| Some(User {
        id: u["id"].as_u64()?, name: u["username"].as_str()?.into(),
        art: u["avatar_url"].as_str().unwrap_or("").into(), followers: u["followers_count"].as_u64().unwrap_or(0),
    })).collect()).unwrap_or_default())
}
pub fn search_playlists(c: &str, t: &str, q: &str) -> R<Vec<Playlist>> {
    let j = api(c, t, "/search/playlists_without_albums", &[("q", q), ("limit", "30")])?;
    Ok(j["collection"].as_array().map(|a| a.iter().filter_map(|p| Some(Playlist {
        id: p["id"].as_u64()?, title: p["title"].as_str()?.into(),
        user: p["user"]["username"].as_str().unwrap_or("").into(),
        art: p["artwork_url"].as_str().or(p["user"]["avatar_url"].as_str()).unwrap_or("").into(),
        n: p["track_count"].as_u64().unwrap_or(0),
    })).collect()).unwrap_or_default())
}
pub fn charts(c: &str, t: &str, kind: &str, genre: &str) -> R<Vec<Track>> {
    Ok(tracks(&api(c, t, "/charts", &[("kind", kind), ("genre", genre), ("limit", "50")])?))
}
pub fn user_tracks(c: &str, t: &str, id: u64) -> R<Vec<Track>> {
    Ok(tracks(&api(c, t, &format!("/users/{id}/tracks"), &[("limit", "50")])?))
}
pub fn related(c: &str, t: &str, id: u64) -> R<Vec<Track>> {
    Ok(tracks(&api(c, t, &format!("/tracks/{id}/related"), &[("limit", "40")])?))
}
pub fn tracks_by_ids(c: &str, t: &str, ids: &[u64]) -> R<Vec<Track>> {
    let mut out = vec![];
    for ch in ids.chunks(30) {
        let s = ch.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let j = api(c, t, "/tracks", &[("ids", s.as_str())])?;
        out.extend(j.as_array().map(|a| a.iter().filter_map(track).collect::<Vec<_>>()).unwrap_or_default());
    }
    out.sort_by_key(|x| ids.iter().position(|&i| i == x.id));
    Ok(out)
}
pub fn playlist(c: &str, t: &str, id: u64) -> R<Vec<Track>> {
    let j = api(c, t, &format!("/playlists/{id}"), &[])?;
    let ids: Vec<u64> = j["tracks"].as_array().ok_or("bad playlist")?.iter().filter_map(|x| x["id"].as_u64()).collect();
    tracks_by_ids(c, t, &ids)
}
pub fn comments(c: &str, t: &str, id: u64) -> R<Vec<Comment>> {
    let j = api(c, t, &format!("/tracks/{id}/comments"), &[("limit", "60")])?;
    Ok(j["collection"].as_array().map(|a| a.iter().map(|x| Comment {
        body: x["body"].as_str().unwrap_or("").into(), user: x["user"]["username"].as_str().unwrap_or("").into(),
        at: x["timestamp"].as_f64().unwrap_or(0.0) as f32 / 1000.0,
    }).collect()).unwrap_or_default())
}
pub fn wave(u: &str) -> R<Vec<f32>> {
    let j: Value = ureq::get(u).call().map_err(e)?.into_json().map_err(e)?;
    let h = j["height"].as_f64().unwrap_or(140.0) as f32;
    Ok(j["samples"].as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).map(|x| x as f32 / h).collect()).unwrap_or_default())
}
pub fn me(c: &str, t: &str) -> R<u64> { api(c, t, "/me", &[])?["id"].as_u64().ok_or("ログイン失敗(トークンを確認)".into()) }
pub fn my_likes(c: &str, t: &str) -> R<Vec<Track>> {
    let id = me(c, t)?;
    Ok(tracks(&api(c, t, &format!("/users/{id}/track_likes"), &[("limit", "100")])?))
}
pub fn feed(c: &str, t: &str) -> R<Vec<Track>> { Ok(tracks(&api(c, t, "/stream", &[("limit", "50")])?)) }
pub fn like(c: &str, t: &str, tid: u64, on: bool) -> R<()> {
    let id = me(c, t)?;
    ureq::request(if on { "PUT" } else { "DELETE" }, &format!("{API}/users/{id}/track_likes/{tid}"))
        .set("User-Agent", UA).set("Authorization", &format!("OAuth {t}")).query("client_id", c)
        .call().map_err(e)?;
    Ok(())
}
pub fn audio(c: &str, t: &str, id: u64) -> R<(Track, Vec<u8>)> {
    let tr = track(&api(c, t, &format!("/tracks/{id}"), &[])?).ok_or("track?")?;
    let pick = tr.tr.iter().find(|x| x.1 == "progressive" && x.2.contains("mpeg"))
        .or_else(|| tr.tr.iter().find(|x| x.1 == "hls" && x.2.contains("mpeg")))
        .ok_or("再生できる形式がありません (Go+限定など)")?.clone();
    let j: Value = ureq::get(&pick.0).set("User-Agent", UA).query("client_id", c)
        .query("track_authorization", &tr.auth).call().map_err(e)?.into_json().map_err(e)?;
    let u = j["url"].as_str().ok_or("no url")?;
    let mut v = Vec::new();
    if pick.1 == "progressive" {
        ureq::get(u).call().map_err(e)?.into_reader().read_to_end(&mut v).map_err(e)?;
    } else {
        for l in text(u)?.lines().filter(|l| l.starts_with("http")) {
            ureq::get(l).call().map_err(e)?.into_reader().read_to_end(&mut v).map_err(e)?;
        }
    }
    Ok((tr, v))
}
