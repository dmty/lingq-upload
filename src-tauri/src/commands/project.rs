use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::core::audio::AbsorbPolicy;
use crate::core::epub::{parse_epub, Chapter, ChapterId, ChapterKind};
use crate::core::identity::ProjectId;
use crate::core::job::{plan_preview, resolve_audio_tracks, PlanStep};
use crate::core::project::{filter_cover_chapter, Project};
use crate::core::store::{ProjectStore, StoreError};
use crate::core::text::read_text_for_upload;
use crate::error::AppError;
use crate::ingest::TextSource;

/// Picker-facing projection of [`Chapter`] without the body. Picker rows only
/// need identity + label + kind; shipping the body over IPC would cost tens
/// of MB on book-length inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ChapterMeta {
    pub id: ChapterId,
    pub order: usize,
    pub title: String,
    pub kind: ChapterKind,
}

impl From<Chapter> for ChapterMeta {
    fn from(c: Chapter) -> Self {
        Self {
            id: c.id,
            order: c.order,
            title: c.title,
            kind: c.kind,
        }
    }
}

/// Load a persisted project by its `join_key`.
///
/// The frontend reaches Match and Run routes with a stringified key in the URL
/// (e.g. `asin:B0...`, `isbn13:978...`, `uuid:...`, `ch:<hex>`). This command
/// resolves that key back to the full [`Project`] so the UI can render
/// receipts, settings, and rebuild a ProjectId for typed downstream commands
/// (notably `cmd_matcher_resolve`).
#[tauri::command]
#[specta::specta]
pub async fn cmd_project_load(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    key: String,
) -> Result<Project, AppError> {
    let summaries = store
        .list()
        .map_err(|e| AppError::Other(format!("store.list: {e}")))?;
    let summary = summaries
        .into_iter()
        .find(|s| s.id.join_key() == key)
        .ok_or_else(|| AppError::Other(format!("project not found: {key}")))?;
    let project = store
        .get(&summary.id)
        .map_err(|e| AppError::Other(format!("store.get: {e}")))?
        .ok_or_else(|| AppError::Other(format!("project not found: {key}")))?;
    Ok(project)
}

/// Replace the project's skipped-chapter set wholesale.
///
/// The picker UI debounces user edits and flushes the resulting selection
/// here. `ProjectStore::set_selection` is atomic per AD-022.
#[tauri::command]
#[specta::specta]
pub async fn cmd_set_selection(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
    skipped_ids: Vec<ChapterId>,
) -> Result<(), AppError> {
    store
        .set_selection(&project_id, &skipped_ids)
        .map_err(|e| match e {
            StoreError::NotFound { key } => AppError::Other(format!("project not found: {key}")),
            other => AppError::Other(format!("store.set_selection: {other}")),
        })?;
    Ok(())
}

/// List the parsed chapters of a project's text source so the picker can
/// render rows. Re-parses on each call — the picker is short-lived UI so
/// the cost is acceptable; a future iteration may cache.
#[tauri::command]
#[specta::specta]
pub async fn cmd_project_chapters(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
) -> Result<Vec<ChapterMeta>, AppError> {
    project_chapters_impl(&**store, &project_id).await
}

/// Tauri-agnostic core used by [`cmd_project_chapters`] and integration tests.
pub async fn project_chapters_impl(
    store: &dyn ProjectStore,
    project_id: &ProjectId,
) -> Result<Vec<ChapterMeta>, AppError> {
    let project = store
        .get(project_id)
        .map_err(|e| AppError::Other(format!("store.get: {e}")))?
        .ok_or_else(|| AppError::Other("project not found".into()))?;
    match &project.sources.text {
        TextSource::Epub(path) => {
            let chapters =
                parse_epub(path).map_err(|e| AppError::Other(format!("parse_epub: {e}")))?;
            let chapters = filter_cover_chapter(chapters, project.cover_source_href.as_deref());
            Ok(chapters.into_iter().map(ChapterMeta::from).collect())
        }
        TextSource::LooseFiles { paths } => Ok(paths
            .iter()
            .enumerate()
            .map(|(i, p)| ChapterMeta {
                id: ChapterId::from_order(i),
                order: i,
                title: p
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| format!("Chapter {}", i + 1)),
                kind: ChapterKind::default(),
            })
            .collect()),
        // Audio-only: the tracks are the selectable units, so the picker
        // lists one row per track and `skipped_chapters` gates them by order.
        TextSource::Missing => audio_track_chapters(&project).await,
    }
}

/// One `ChapterMeta` per audio track, order-indexed so a `ChapterId` maps
/// straight back to a track position. Used when the project has no text.
///
/// Resolved through `resolve_audio_tracks` — the same function the upload plan
/// uses — because one file can expand into many tracks (m4b chapter atoms).
/// Listing raw file paths here would number the rows differently from the plan
/// and make a skip land on the wrong track.
async fn audio_track_chapters(project: &Project) -> Result<Vec<ChapterMeta>, AppError> {
    let tracks = resolve_audio_tracks(project).await?;
    Ok(tracks
        .iter()
        .enumerate()
        .map(|(i, t)| ChapterMeta {
            id: ChapterId::from_order(i),
            order: i,
            title: t
                .title
                .clone()
                .or_else(|| t.path.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_else(|| format!("Track {}", i + 1)),
            kind: ChapterKind::default(),
        })
        .collect())
}

/// Return one chapter's body on demand. The list projection (`ChapterMeta`) is
/// body-less; callers fetch full text only when they need to inspect it.
#[tauri::command]
#[specta::specta]
pub async fn cmd_chapter_text(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
    chapter_id: ChapterId,
) -> Result<String, AppError> {
    chapter_text(&**store, &project_id, &chapter_id).await
}

/// The upload queue for a project, so the run screen can show every chapter
/// it will upload before the first one finishes. Read-only; re-resolves the
/// sources on each call the same way `cmd_project_chapters` does.
#[tauri::command]
#[specta::specta]
pub async fn cmd_project_plan_preview(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
) -> Result<Vec<PlanStep>, AppError> {
    plan_preview(&**store, &project_id).await
}

/// Tauri-agnostic core: takes a store reference directly so integration tests
/// can exercise the logic without constructing a Tauri runtime (which fails to
/// load on the GitHub Windows runner).
pub async fn chapter_text(
    store: &dyn ProjectStore,
    project_id: &ProjectId,
    chapter_id: &ChapterId,
) -> Result<String, AppError> {
    let project = store
        .get(project_id)
        .map_err(|e| AppError::Other(format!("store.get: {e}")))?
        .ok_or_else(|| AppError::Other("project not found".into()))?;
    match &project.sources.text {
        TextSource::Epub(path) => {
            let chapters =
                parse_epub(path).map_err(|e| AppError::Other(format!("parse_epub: {e}")))?;
            let chapters = filter_cover_chapter(chapters, project.cover_source_href.as_deref());
            chapters
                .into_iter()
                .find(|c| &c.id == chapter_id)
                .map(|c| c.body)
                .ok_or_else(|| AppError::Other(format!("chapter '{chapter_id}' not found")))
        }
        TextSource::LooseFiles { paths } => {
            let idx = chapter_id.order_index().ok_or_else(|| {
                AppError::Other(format!("chapter id '{chapter_id}' is not order-indexed"))
            })?;
            let path = paths
                .get(idx)
                .ok_or_else(|| AppError::Other(format!("chapter index {idx} out of range")))?;
            read_text_for_upload(path).map_err(|e| AppError::Other(format!("read: {e}")))
        }
        // Audio-only: the body arrives from LingQ's transcription after
        // upload, so there is nothing local to show.
        TextSource::Missing => Ok(String::new()),
    }
}

/// Persist the chapter-divider absorb policy for a project.
#[tauri::command]
#[specta::specta]
pub async fn cmd_set_absorb_policy(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
    policy: AbsorbPolicy,
) -> Result<(), AppError> {
    store
        .update(&project_id, &mut |p| p.absorb_policy = policy)
        .map_err(|e| match e {
            StoreError::NotFound { key } => AppError::Other(format!("project not found: {key}")),
            other => AppError::Other(format!("store.update: {other}")),
        })?;
    Ok(())
}

/// Persist the project's cover image. When `cover_path` is `Some(src)`, the
/// source file is copied into the project directory as
/// `<projects>/<slug>/cover.<ext>` (any prior sidecar at a different
/// extension is removed first). When `cover_path` is `None`, any existing
/// sidecar is deleted. In either case `cover_uploaded_to_lingq` is reset
/// so the next lesson upload re-pushes the cover.
#[tauri::command]
#[specta::specta]
pub async fn cmd_set_cover(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
    cover_path: Option<String>,
) -> Result<(), AppError> {
    set_cover_impl(store.inner().as_ref(), &project_id, cover_path)
}

const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp"];

/// Basename of the pre-crop cover kept beside `cover.{ext}`.
const ORIGINAL_STEM: &str = "cover-original";

fn checked_ext(path: &std::path::Path) -> Result<String, AppError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .ok_or_else(|| AppError::Unsupported("cover image path has no extension".into()))?
        .to_ascii_lowercase();
    if COVER_EXTS.contains(&ext.as_str()) {
        Ok(ext)
    } else {
        Err(AppError::Unsupported(format!(
            "unsupported cover image extension: {ext}"
        )))
    }
}

/// Delete every `{stem}.{ext}` sidecar except `keep`.
fn purge_sidecars(dir: &std::path::Path, stem: &str, keep: Option<&std::path::Path>) {
    for ext in COVER_EXTS {
        let cand = dir.join(format!("{stem}.{ext}"));
        if Some(cand.as_path()) != keep && cand.exists() {
            let _ = std::fs::remove_file(&cand);
        }
    }
}

pub fn set_cover_impl(
    store: &dyn ProjectStore,
    project_id: &ProjectId,
    cover_path: Option<String>,
) -> Result<(), AppError> {
    let project_dir = store
        .project_dir(project_id)
        .ok_or_else(|| AppError::Other("store has no filesystem backing".into()))?;
    std::fs::create_dir_all(&project_dir)
        .map_err(|e| AppError::Other(format!("create project dir: {e}")))?;

    let new_path: Option<std::path::PathBuf> = match cover_path {
        Some(src_str) => {
            let src = std::path::PathBuf::from(&src_str);
            let ext = checked_ext(&src)?;
            let dst = project_dir.join(format!("cover.{ext}"));
            purge_sidecars(&project_dir, "cover", Some(&dst));
            // Copy into project dir unless src is already that exact path.
            if src != dst {
                std::fs::copy(&src, &dst)
                    .map_err(|e| AppError::Other(format!("copy cover: {e}")))?;
            }
            Some(dst)
        }
        None => {
            purge_sidecars(&project_dir, "cover", None);
            None
        }
    };
    // A freshly picked (or cleared) cover makes any kept original meaningless.
    purge_sidecars(&project_dir, ORIGINAL_STEM, None);

    store
        .update(project_id, &mut |p| {
            p.cover_path = new_path.clone();
            p.cover_original_path = None;
            p.cover_uploaded_to_lingq = false;
        })
        .map_err(|e| match e {
            StoreError::NotFound { key } => AppError::Other(format!("project not found: {key}")),
            other => AppError::Other(format!("store.update: {other}")),
        })?;
    Ok(())
}

/// Where the cover lives after a crop: the visible image, plus the pre-crop
/// original the next crop re-cuts from.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
pub struct CoverPaths {
    pub cover: String,
    pub original: Option<String>,
}

/// Write already-encoded image bytes as the project's cover — the crop
/// editor's save path. The cover being replaced is promoted to
/// `cover-original.{ext}` the first time, so later crops re-cut the full
/// image rather than compounding the previous crop's re-encode loss.
///
/// Unlike `cmd_set_cover` this leaves `cover_use` alone: a crop edits the
/// cover the user already chose, it does not choose a new one.
#[tauri::command]
#[specta::specta]
pub async fn cmd_set_cover_bytes(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
    bytes: Vec<u8>,
    ext: String,
) -> Result<CoverPaths, AppError> {
    set_cover_bytes_impl(store.inner().as_ref(), &project_id, bytes, &ext)
}

pub fn set_cover_bytes_impl(
    store: &dyn ProjectStore,
    project_id: &ProjectId,
    bytes: Vec<u8>,
    ext: &str,
) -> Result<CoverPaths, AppError> {
    if bytes.is_empty() {
        return Err(AppError::Unsupported("cover image is empty".into()));
    }
    let ext = ext.to_ascii_lowercase();
    if !COVER_EXTS.contains(&ext.as_str()) {
        return Err(AppError::Unsupported(format!(
            "unsupported cover image extension: {ext}"
        )));
    }
    let project_dir = store
        .project_dir(project_id)
        .ok_or_else(|| AppError::Other("store has no filesystem backing".into()))?;
    std::fs::create_dir_all(&project_dir)
        .map_err(|e| AppError::Other(format!("create project dir: {e}")))?;
    let dst = project_dir.join(format!("cover.{ext}"));

    // Promote-then-write inside the closure so it shares the store's
    // per-project lock with the field update (no TOCTOU against a concurrent
    // set_cover landing between the read and the write).
    let mut io_err: Option<String> = None;
    let mut original: Option<std::path::PathBuf> = None;
    store
        .update(project_id, &mut |p| {
            let kept = match p.cover_original_path.clone() {
                Some(o) if o.exists() => Some(o),
                _ => match p.cover_path.clone() {
                    Some(cur) if cur.exists() => match checked_ext(&cur) {
                        Ok(cur_ext) => {
                            let o = project_dir.join(format!("{ORIGINAL_STEM}.{cur_ext}"));
                            purge_sidecars(&project_dir, ORIGINAL_STEM, Some(&o));
                            match std::fs::rename(&cur, &o) {
                                Ok(()) => Some(o),
                                Err(e) => {
                                    io_err = Some(format!("keep original cover: {e}"));
                                    return;
                                }
                            }
                        }
                        // Cover with an extension we cannot name; crop still
                        // saves, there is just nothing to re-crop from later.
                        Err(_) => None,
                    },
                    _ => None,
                },
            };
            // Write first: `fs::write` truncates in place, so a failed save
            // must not have already deleted the cover it was replacing.
            if let Err(e) = std::fs::write(&dst, &bytes) {
                io_err = Some(format!("write cover: {e}"));
                return;
            }
            purge_sidecars(&project_dir, "cover", Some(&dst));
            p.cover_path = Some(dst.clone());
            p.cover_original_path = kept.clone();
            p.cover_uploaded_to_lingq = false;
            original = kept;
        })
        .map_err(|e| match e {
            StoreError::NotFound { key } => AppError::Other(format!("project not found: {key}")),
            other => AppError::Other(format!("store.update: {other}")),
        })?;
    if let Some(msg) = io_err {
        return Err(AppError::Other(msg));
    }
    Ok(CoverPaths {
        cover: dst.to_string_lossy().into_owned(),
        original: original.map(|p| p.to_string_lossy().into_owned()),
    })
}

/// Toggle whether the project's cover should be pushed to LingQ on the
/// next lesson upload.
#[tauri::command]
#[specta::specta]
pub async fn cmd_set_cover_use(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
    value: bool,
) -> Result<(), AppError> {
    store
        .update(&project_id, &mut |p| {
            p.cover_use = value;
        })
        .map_err(|e| match e {
            StoreError::NotFound { key } => AppError::Other(format!("project not found: {key}")),
            other => AppError::Other(format!("store.update: {other}")),
        })?;
    Ok(())
}

/// Mark the chapter↔track mapping as user-confirmed. Sets
/// `confirmed_at = Some(Timestamp::now())`. Idempotent — re-confirming
/// overwrites the timestamp.
#[tauri::command]
#[specta::specta]
pub async fn cmd_confirm_mapping(
    store: tauri::State<'_, Arc<dyn ProjectStore>>,
    project_id: ProjectId,
) -> Result<(), AppError> {
    confirm_mapping_impl(store.inner().as_ref(), &project_id)
}

pub fn confirm_mapping_impl(
    store: &dyn ProjectStore,
    project_id: &ProjectId,
) -> Result<(), AppError> {
    // Gate inside the update closure so the mapping check and the stamp share
    // the store's per-project lock (no TOCTOU with concurrent mapping ops).
    let mut had_mapping = false;
    store
        .update(project_id, &mut |p| {
            if p.mapping.is_some() {
                had_mapping = true;
                p.confirmed_at = Some(jiff::Timestamp::now());
            }
        })
        .map_err(|e| match e {
            StoreError::NotFound { key } => AppError::Other(format!("project not found: {key}")),
            other => AppError::Other(format!("store.update: {other}")),
        })?;
    if !had_mapping {
        return Err(AppError::Other("mapping not set".into()));
    }
    Ok(())
}

#[cfg(test)]
mod confirm_mapping_tests {
    use super::*;
    use crate::core::identity::ProjectId;
    use crate::core::matcher::MappingState;
    use crate::core::project::Project;
    use crate::core::store::{InMemoryProjectStore, ProjectStore};

    fn seed(store: &dyn ProjectStore, mapping: Option<MappingState>) -> ProjectId {
        let id = ProjectId::from_title_author("Book", "Author");
        let mut p = Project::new_test(id.clone(), "Book");
        p.mapping = mapping;
        store.put(&p).unwrap();
        id
    }

    #[test]
    fn sets_confirmed_at_when_mapping_present() {
        let store = InMemoryProjectStore::default();
        let mapping = MappingState::default();
        let id = seed(&store, Some(mapping));
        confirm_mapping_impl(&store, &id).unwrap();
        let p = store.get(&id).unwrap().unwrap();
        assert!(p.confirmed_at.is_some());
    }

    #[test]
    fn errors_when_mapping_missing() {
        let store = InMemoryProjectStore::default();
        let id = seed(&store, None);
        let res = confirm_mapping_impl(&store, &id);
        assert!(res.is_err());
        let p = store.get(&id).unwrap().unwrap();
        assert!(p.confirmed_at.is_none());
    }

    #[test]
    fn idempotent_overwrite() {
        let store = InMemoryProjectStore::default();
        let id = seed(&store, Some(MappingState::default()));
        confirm_mapping_impl(&store, &id).unwrap();
        let first = store.get(&id).unwrap().unwrap().confirmed_at.unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        confirm_mapping_impl(&store, &id).unwrap();
        let second = store.get(&id).unwrap().unwrap().confirmed_at.unwrap();
        assert!(second >= first);
    }
}
