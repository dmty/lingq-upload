//! Custom `audio://` URI scheme for `<audio>` playback.
//!
//! WebKit on macOS refuses to decode media served over the `asset://`
//! protocol — even when Content-Type is set correctly — for AAC streams in
//! MP4 / m4b containers. Registering our own scheme with proper Range
//! support and an explicit audio MIME header sidesteps that.
//!
//! URL shape: `audio://localhost/<urlencoded-absolute-path>`.
//! The frontend builds it via `percent-encoding` on the bucket's
//! `audioPath` (see `src/lib/audio.ts::audioUrl`).

use std::cmp::min;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use percent_encoding::percent_decode_str;
use tauri::http::{header, Request, Response, StatusCode};
use tauri::{Runtime, UriSchemeContext};

/// Cap on the bytes served when the request names no end (`bytes=N-`, or no
/// Range at all), so such a request cannot slurp a 1 GB audiobook into RAM.
///
/// Explicit ranges must be served in full: WebKit reads an MP4 sample table in
/// one request (18 MB for a 30 h book) and fails the load on a shorter reply.
const MAX_IMPLICIT_BYTES: u64 = 16 * 1024 * 1024;

pub fn handler<R: Runtime>(
    _ctx: UriSchemeContext<'_, R>,
    req: Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    serve(&req)
}

fn serve(req: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let uri = req.uri();
    let raw_path = uri.path().trim_start_matches('/');
    let decoded = percent_decode_str(raw_path)
        .decode_utf8_lossy()
        .into_owned();
    let path = PathBuf::from(decoded);

    let Ok(mut file) = File::open(&path) else {
        return error(StatusCode::NOT_FOUND, "file not found");
    };
    let Ok(meta) = file.metadata() else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "stat failed");
    };
    let size = meta.len();
    let mime = mime_for(&path);

    let range = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_range);

    let start = range.map_or(0, |(start, _)| start);
    if range.is_some() && start >= size {
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{size}"))
            .body(Vec::new())
            .expect("static response");
    }
    let available = size - start;
    let len = match range {
        Some((_, Some(end))) => min(end - start, available - 1) + 1,
        _ => min(available, MAX_IMPLICIT_BYTES),
    };
    let mut buf = vec![0u8; len as usize];
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut buf).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "read failed");
    }

    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, len.to_string());
    if range.is_some() || len < size {
        let end = start + len - 1;
        response = response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    response.body(buf).expect("static response")
}

fn parse_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes=")?;
    let first = rest.split(',').next()?;
    let (start_s, end_s) = first.split_once('-')?;
    let start: u64 = start_s.parse().ok()?;
    let end = if end_s.is_empty() {
        None
    } else {
        Some(end_s.parse().ok()?)
    };
    if end.is_some_and(|end| end < start) {
        return None;
    }
    Some((start, end))
}

fn mime_for(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("mp3") => "audio/mpeg",
        Some("m4a" | "m4b" | "mp4" | "aac") => "audio/mp4",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("wav") => "audio/wav",
        _ => "application/octet-stream",
    }
}

fn error(status: StatusCode, msg: &'static str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(msg.as_bytes().to_vec())
        .expect("static response")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serve a sparse file of `size` bytes and return the status, Content-Range,
    /// Content-Length and body length.
    fn get(size: u64, range: Option<&str>) -> (u16, Option<String>, Option<u64>, u64) {
        let file = tempfile::NamedTempFile::new().expect("tmp");
        file.as_file().set_len(size).expect("set_len");
        let path = file
            .path()
            .to_str()
            .expect("utf-8 path")
            .replace('/', "%2F");
        let mut req = Request::builder().uri(format!("audio://localhost/{path}"));
        if let Some(range) = range {
            req = req.header(header::RANGE, range);
        }
        let res = serve(&req.body(Vec::new()).expect("request"));
        let text = |name| {
            let value = res.headers().get(name)?;
            Some(value.to_str().expect("ascii").to_owned())
        };
        (
            res.status().as_u16(),
            text(header::CONTENT_RANGE),
            text(header::CONTENT_LENGTH).map(|v| v.parse().expect("number")),
            res.body().len() as u64,
        )
    }

    const BIG: u64 = MAX_IMPLICIT_BYTES + 10;

    #[test]
    fn caps_requests_that_name_no_end() {
        let range = |start: u64, end: u64| Some(format!("bytes {start}-{end}/{BIG}"));
        let cap = MAX_IMPLICIT_BYTES;
        let first = (206, range(0, cap - 1), Some(cap), cap);
        assert_eq!(get(BIG, Some("bytes=0-")), first);
        assert_eq!(get(BIG, None), first);
        let rest = get(BIG, Some(&format!("bytes={cap}-")));
        assert_eq!(rest, (206, range(cap, BIG - 1), Some(10), 10));
    }

    #[test]
    fn serves_explicit_ranges_in_full() {
        let last = BIG - 1;
        let whole = (206, Some(format!("bytes 0-{last}/{BIG}")), Some(BIG), BIG);
        assert_eq!(get(BIG, Some(&format!("bytes=0-{last}"))), whole);
        assert_eq!(get(BIG, Some("bytes=0-99999999999")), whole);
    }

    #[test]
    fn serves_small_files_whole_without_a_range() {
        assert_eq!(get(100, None), (200, None, Some(100), 100));
        assert_eq!(get(100, Some("bytes=10-5")), (200, None, Some(100), 100));
        assert_eq!(get(0, None), (200, None, Some(0), 0));
    }

    #[test]
    fn rejects_ranges_past_the_end() {
        let (status, range, ..) = get(100, Some("bytes=100-"));
        assert_eq!((status, range.as_deref()), (416, Some("bytes */100")));
        assert_eq!(get(0, Some("bytes=0-")).0, 416);
    }

    #[test]
    fn parse_range_accepts_closed_and_open_ranges() {
        assert_eq!(parse_range("bytes=0-1"), Some((0, Some(1))));
        assert_eq!(parse_range("bytes=5-5"), Some((5, Some(5))));
        assert_eq!(parse_range("bytes=10-"), Some((10, None)));
    }

    #[test]
    fn parse_range_ignores_inverted_range() {
        assert_eq!(parse_range("bytes=10-5"), None);
    }
}
