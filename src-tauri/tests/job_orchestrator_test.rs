//! End-to-end orchestrator tests.

use lingq_upload_lib::core::audio::AbsorbPolicy;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use mockito::{Matcher, Server, ServerGuard};
use secrecy::SecretString;
use tokio_util::sync::CancellationToken;

use lingq_upload_lib::core::epub::ChapterId;
use lingq_upload_lib::core::identity::ProjectId;
use lingq_upload_lib::core::job::{plan_preview, run_project_job, JobSink};
use lingq_upload_lib::core::matcher::{BucketPreview, MismatchCondition, MismatchResponse};
use lingq_upload_lib::core::project::{
    ChapterReceipt, MatcherDecision, Project, ProjectSettings, ProjectSources, ProjectStage,
    SCHEMA_V1,
};
use lingq_upload_lib::core::store::{InMemoryProjectStore, ProjectStore};
use lingq_upload_lib::error::AppError;
use lingq_upload_lib::ingest::{AudioSource, TextSource};
use lingq_upload_lib::lingq::{LanguageCode, LingqClient};
use lingq_upload_lib::transcribe::{
    AlignSource, DetectedRange, DetectedRangeError, DetectionEvidence,
};

#[derive(Default, Clone)]
struct RecordingSink {
    events: Arc<Mutex<Vec<RecordedEvent>>>,
}

#[derive(Debug, Clone, PartialEq)]
enum RecordedEvent {
    Started,
    Uploading,
    Progress(f32),
    ChapterDone {
        chapter_index: usize,
        lesson_id: i64,
        degraded: bool,
    },
    Cancelled,
    Result(bool, serde_json::Value),
    NeedsMatch,
}

impl JobSink for RecordingSink {
    fn started(&mut self, _strategy: Option<lingq_upload_lib::core::epub::EpubVendor>) {
        self.events.lock().unwrap().push(RecordedEvent::Started);
    }
    fn uploading(&mut self) {
        self.events.lock().unwrap().push(RecordedEvent::Uploading);
    }
    fn progress(&mut self, pct: f32, _message: Option<String>) {
        self.events
            .lock()
            .unwrap()
            .push(RecordedEvent::Progress(pct));
    }
    fn chapter_done(&mut self, chapter_index: usize, lesson_id: i64, degraded: bool) {
        self.events
            .lock()
            .unwrap()
            .push(RecordedEvent::ChapterDone {
                chapter_index,
                lesson_id,
                degraded,
            });
    }
    fn cancelled(&mut self) {
        self.events.lock().unwrap().push(RecordedEvent::Cancelled);
    }
    fn result(&mut self, ok: bool, payload: serde_json::Value) {
        self.events
            .lock()
            .unwrap()
            .push(RecordedEvent::Result(ok, payload));
    }
    fn needs_match(
        &mut self,
        _title: String,
        _chapters: usize,
        _tracks: usize,
        _condition: MismatchCondition,
        _options: Vec<MismatchResponse>,
        _preselect: MismatchResponse,
        _bucket_preview: Option<Vec<BucketPreview>>,
    ) {
        self.events.lock().unwrap().push(RecordedEvent::NeedsMatch);
    }
}

struct Fixture {
    server: ServerGuard,
    store: Arc<dyn ProjectStore>,
    project_id: ProjectId,
    audio_dir: tempfile::TempDir,
}

fn make_chapter_files(dir: &Path, count: usize) -> Vec<PathBuf> {
    (0..count)
        .map(|i| {
            let p = dir.join(format!("ch_{:02}.txt", i + 1));
            std::fs::write(&p, format!("Body of chapter {}.\n", i + 1)).unwrap();
            p
        })
        .collect()
}

async fn make_fixture(chapters: usize) -> Fixture {
    make_fixture_with_counts(chapters, chapters).await
}

async fn make_fixture_with_counts(chapters: usize, tracks: usize) -> Fixture {
    let server = Server::new_async().await;
    let store: Arc<dyn ProjectStore> = Arc::new(InMemoryProjectStore::new());

    // Stage `tracks` copies of the probe fixture into a fresh audio folder.
    let audio_dir = tempfile::tempdir().unwrap();
    let probe =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/probe_3min.mp3");
    for i in 0..tracks {
        let dst = audio_dir.path().join(format!("track_{:02}.mp3", i + 1));
        std::fs::copy(&probe, &dst).unwrap();
    }

    // Loose-files text source — one .txt per chapter, sorted lexically.
    let text_dir = tempfile::tempdir().unwrap();
    let text_paths = make_chapter_files(text_dir.path(), chapters);
    // Leak the tempdir so the files survive — InMemoryProjectStore holds the path.
    std::mem::forget(text_dir);

    let id = ProjectId::from_title_author("My Book", "Author");
    let project = Project {
        schema_version: SCHEMA_V1,
        id: id.clone(),
        sources: ProjectSources {
            text: TextSource::LooseFiles { paths: text_paths },
            audio: Some(AudioSource::Folder(audio_dir.path().to_path_buf())),
            chapter_manifest: None,
        },
        settings: ProjectSettings {
            language: "ja".into(),
            collection_title: "My Book".into(),
            level: 1,
            tags: vec![],
        },
        receipts: vec![],
        queue_cursor: 0,
        completed_lesson_ids: vec![],
        matcher_decision: None,
        cover_path: None,
        cover_original_path: None,
        authors: vec![],
        series: None,
        lingq_collection_id: None,
        last_activity_at: None,
        stage: Default::default(),
        last_transition_at: None,
        skipped_chapters: vec![],
        absorb_policy: AbsorbPolicy::default(),
        mapping: None,
        confirmed_at: None,
        cover_use: true,
        cover_uploaded_to_lingq: false,
        cover_source_href: None,
        transcribe_consent: None,
    };
    store.put(&project).unwrap();

    Fixture {
        server,
        store,
        project_id: id,
        audio_dir,
    }
}

fn mock_collection(server: &mut ServerGuard, collection_id: i64) {
    // No pin: the job creates the course. Pinned (resume): it confirms by id.
    let _ = server
        .mock("POST", "/api/v3/ja/collections/")
        .with_status(201)
        .with_header("content-type", "application/json")
        .with_body(format!(r#"{{"pk":{collection_id},"title":"My Book"}}"#))
        .create();
    let _ = server
        .mock(
            "GET",
            Matcher::Regex(r"^/api/v3/ja/collections/\d+/$".into()),
        )
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"id":1,"title":"Pinned"}"#)
        .create();
}

fn mock_imports(server: &mut ServerGuard, expected: usize, start_id: i64) {
    // Each successful import returns a fresh lesson id. mockito doesn't have
    // a counter, so we install one mock per expected call, each pinned to a
    // single hit. The exact order isn't enforced by mockito itself — but our
    // assertions check the receipt set, which captures all returned ids.
    for i in 0..expected {
        let id = start_id + i as i64;
        let _ = server
            .mock("POST", "/api/v3/ja/lessons/import/")
            .with_status(201)
            .with_header("content-type", "application/json")
            .with_body(format!(r#"{{"pk":{id}}}"#))
            .expect(1)
            .create();
    }
}

#[tokio::test]
async fn stale_detected_range_emits_terminal_failure() {
    let fixture = make_fixture(3).await;
    fixture
        .store
        .update(&fixture.project_id, &mut |project| {
            project.matcher_decision = Some(MatcherDecision {
                condition: MismatchCondition::ManyToFew,
                response: MismatchResponse::SplitProportional,
                chapter_count: 3,
                track_count: 3,
                user_overrode: false,
                decided_at: Timestamp::now(),
                detection: Some(DetectionEvidence {
                    provider_id: None,
                    align_source: AlignSource::Title,
                    range: DetectedRange {
                        start_chapter_id: ChapterId("missing-boundary".into()),
                        end_chapter_id: ChapterId::from_order(2),
                    },
                    confidence: 1.0,
                    transcript_head_preview: None,
                    transcript_tail_preview: None,
                    detected_at: Timestamp::now(),
                    atom_starts: Vec::new(),
                }),
            });
        })
        .unwrap();
    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();

    let error = run_project_job(
        fixture.store,
        client,
        fixture.project_id,
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AppError::DetectedRange(DetectedRangeError::MissingBoundary(ref id))
            if id == "missing-boundary"
    ));
    let events = sink.events.lock().unwrap().clone();
    assert!(matches!(events.as_slice(), [
        RecordedEvent::Started,
        RecordedEvent::Result(false, payload),
    ] if payload["error"].as_str().is_some_and(|message| message.contains("missing-boundary"))));
}

#[tokio::test]
async fn happy_path_three_chapters_three_tracks() {
    let mut fixture = make_fixture(3).await;
    mock_collection(&mut fixture.server, 4242);
    mock_imports(&mut fixture.server, 3, 1000);

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    let token = CancellationToken::new();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        token,
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let events = sink.events.lock().unwrap().clone();
    let chapter_dones: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            RecordedEvent::ChapterDone {
                chapter_index,
                lesson_id,
                ..
            } => Some((*chapter_index, *lesson_id)),
            _ => None,
        })
        .collect();
    assert_eq!(chapter_dones.len(), 3, "got events {:?}", events);
    assert_eq!(chapter_dones[0].0, 0);
    assert_eq!(chapter_dones[1].0, 1);
    assert_eq!(chapter_dones[2].0, 2);

    assert!(matches!(events.first(), Some(RecordedEvent::Started)));
    assert!(matches!(
        events.last(),
        Some(RecordedEvent::Result(true, _))
    ));

    // The UI marks a row in flight only once uploading starts, so this must
    // land after input resolution and before the first chapter.
    let uploading_at = events
        .iter()
        .position(|e| matches!(e, RecordedEvent::Uploading))
        .expect("uploading not signalled");
    let first_done_at = events
        .iter()
        .position(|e| matches!(e, RecordedEvent::ChapterDone { .. }))
        .unwrap();
    assert!(
        uploading_at > 0 && uploading_at < first_done_at,
        "got events {:?}",
        events
    );

    let project = fixture
        .store
        .get(&fixture.project_id)
        .unwrap()
        .expect("project persisted");
    assert_eq!(project.receipts.len(), 3);
    for (i, r) in project.receipts.iter().enumerate() {
        assert_eq!(r.chapter_index, i);
        assert!(r.lesson_id.is_some(), "chapter {i} missing lesson_id");
        assert!(r.uploaded_at.is_some());
    }
    assert_eq!(project.completed_lesson_ids.len(), 3);

    let _ = fixture.audio_dir; // keep alive
}

async fn run_with(fixture: &Fixture, sink: &mut RecordingSink) -> Result<(), AppError> {
    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        sink,
    )
    .await
}

#[tokio::test]
async fn pinned_collection_is_reused_without_creating_or_title_lookup() {
    let mut fixture = make_fixture(3).await;
    fixture
        .store
        .update(&fixture.project_id, &mut |p| {
            p.lingq_collection_id = Some(777)
        })
        .unwrap();
    let create = fixture
        .server
        .mock("POST", "/api/v3/ja/collections/")
        .expect(0)
        .create();
    let lookup = fixture
        .server
        .mock("GET", Matcher::Regex(r"^/api/v3/ja/collections/my/".into()))
        .expect(0)
        .create();
    let detail = fixture
        .server
        .mock("GET", "/api/v3/ja/collections/777/")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"id":777,"title":"Renamed on LingQ"}"#)
        .expect(1)
        .create();
    mock_imports(&mut fixture.server, 3, 1000);

    run_with(&fixture, &mut RecordingSink::default())
        .await
        .expect("orchestrator run");

    create.assert();
    lookup.assert();
    detail.assert();
    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    assert_eq!(project.lingq_collection_id, Some(777));
    assert_eq!(project.completed_lesson_ids.len(), 3);
}

#[tokio::test]
async fn deleted_pinned_collection_unpins_and_stops_before_uploading() {
    let mut fixture = make_fixture(3).await;
    fixture
        .store
        .update(&fixture.project_id, &mut |p| {
            p.lingq_collection_id = Some(777)
        })
        .unwrap();
    let _detail = fixture
        .server
        .mock("GET", "/api/v3/ja/collections/777/")
        .with_status(404)
        .create();
    let create = fixture
        .server
        .mock("POST", "/api/v3/ja/collections/")
        .expect(0)
        .create();
    let imports = fixture
        .server
        .mock("POST", "/api/v3/ja/lessons/import/")
        .expect(0)
        .create();

    let mut sink = RecordingSink::default();
    run_with(&fixture, &mut sink)
        .await
        .expect_err("deleted course must stop the run");

    create.assert();
    imports.assert();
    let events = sink.events.lock().unwrap().clone();
    assert!(matches!(
        events.last(),
        Some(RecordedEvent::Result(false, _))
    ));
    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    assert_eq!(project.lingq_collection_id, None);
}

#[tokio::test]
async fn cancellation_after_first_chapter_stops_the_run() {
    let mut fixture = make_fixture(3).await;
    mock_collection(&mut fixture.server, 4242);
    // Only the first import should land — we cancel before the second.
    let _import = fixture
        .server
        .mock("POST", "/api/v3/ja/lessons/import/")
        .with_status(201)
        .with_body(r#"{"pk":2001}"#)
        .expect_at_least(1)
        .create();

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let token = CancellationToken::new();
    let token_for_canceller = token.clone();

    // Cancel as soon as the first ChapterDone lands. No iteration cap —
    // first chapter on slow CI runners can take >10 s; bail on Result so
    // we don't hang if the orchestrator finishes before any ChapterDone.
    let sink = RecordingSink::default();
    let events_handle = sink.events.clone();
    let canceller = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let evs = events_handle.lock().unwrap().clone();
            if evs
                .iter()
                .any(|e| matches!(e, RecordedEvent::ChapterDone { .. }))
            {
                token_for_canceller.cancel();
                return;
            }
            if evs.iter().any(|e| matches!(e, RecordedEvent::Result(..))) {
                return;
            }
        }
    });

    let mut sink_for_run = sink.clone();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        token,
        &mut sink_for_run,
    )
    .await
    .expect("orchestrator run");
    canceller.await.unwrap();

    let events = sink.events.lock().unwrap().clone();
    let done_count = events
        .iter()
        .filter(|e| matches!(e, RecordedEvent::ChapterDone { .. }))
        .count();
    assert!(done_count >= 1, "got events {:?}", events);
    assert!(
        events.iter().any(|e| matches!(e, RecordedEvent::Cancelled)),
        "expected Cancelled, got {:?}",
        events,
    );

    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    // Receipts are pre-populated at Mapped, so the Vec is full-length even on
    // a cancelled run. The signal that the run was partial is that some slots
    // still have `lesson_id = None`.
    let uploaded = project
        .receipts
        .iter()
        .filter(|r| r.lesson_id.is_some())
        .count();
    assert!(
        uploaded < 3,
        "expected partial uploads; got {} of {}",
        uploaded,
        project.receipts.len(),
    );

    let _ = fixture.audio_dir;
}

#[tokio::test]
async fn resume_skips_chapters_already_uploaded() {
    let mut fixture = make_fixture(3).await;
    mock_collection(&mut fixture.server, 4242);
    // Only two imports — chapter 0 is already done.
    mock_imports(&mut fixture.server, 2, 2000);

    let mut project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    project.receipts.push(ChapterReceipt {
        chapter_index: 0,
        track_index: Some(0),
        lesson_id: Some(999),
        degraded: false,
        uploaded_at: Some(Timestamp::now()),
    });
    project.queue_cursor = 1;
    project.completed_lesson_ids.push(999);
    fixture.store.put(&project).unwrap();

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let events = sink.events.lock().unwrap().clone();
    let done_indices: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            RecordedEvent::ChapterDone { chapter_index, .. } => Some(*chapter_index),
            _ => None,
        })
        .collect();
    assert_eq!(done_indices, vec![1, 2], "got events {:?}", events);

    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    assert_eq!(project.receipts.len(), 3);
    assert_eq!(project.receipts[0].lesson_id, Some(999));

    let _ = fixture.audio_dir;
}

/// PairAccept with more tracks than chapters: paired chapters use real
/// chapter text; leftover tracks ship as degraded audio-only lessons with
/// a single-space body. 2 chapters + 4 tracks → 4 import calls, 4 receipts;
/// receipts 0/1 carry chapter body, 2/3 are degraded with " ".
#[tokio::test]
async fn pair_accept_uploads_leftover_tracks_as_audio_only() {
    let mut fixture = make_fixture_with_counts(2, 4).await;
    mock_collection(&mut fixture.server, 4242);
    mock_imports(&mut fixture.server, 4, 5000);

    // Record the PairAccept decision up front so the orchestrator skips the
    // NeedsMatch pause and runs the plan_from_decision path.
    let mut project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    project.matcher_decision = Some(MatcherDecision {
        condition: MismatchCondition::CountOff,
        response: MismatchResponse::PairAccept,
        chapter_count: 2,
        track_count: 4,
        user_overrode: false,
        decided_at: Timestamp::now(),
        detection: None,
    });
    fixture.store.put(&project).unwrap();

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let events = sink.events.lock().unwrap().clone();
    let done_count = events
        .iter()
        .filter(|e| matches!(e, RecordedEvent::ChapterDone { .. }))
        .count();
    assert_eq!(
        done_count, 4,
        "expected 4 ChapterDone events; got {:?}",
        events
    );
    assert!(matches!(
        events.last(),
        Some(RecordedEvent::Result(true, _))
    ));

    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    assert_eq!(
        project.receipts.len(),
        4,
        "four receipts (2 paired + 2 leftover)"
    );

    // Paired receipts (chapter_index 0, 1) are not degraded.
    let paired: Vec<_> = project
        .receipts
        .iter()
        .filter(|r| r.chapter_index < 2)
        .collect();
    assert_eq!(paired.len(), 2);
    assert!(
        paired.iter().all(|r| !r.degraded),
        "paired receipts must not be degraded"
    );

    // Leftover receipts (chapter_index 2, 3 — synthetic = track index) ARE
    // degraded. The orchestrator emits `chapter_index: k` for leftovers so
    // resume-skip semantics work without colliding with paired chapters.
    let leftover: Vec<_> = project
        .receipts
        .iter()
        .filter(|r| r.chapter_index >= 2)
        .collect();
    assert_eq!(leftover.len(), 2, "got {:?}", project.receipts);
    assert!(
        leftover.iter().all(|r| r.degraded),
        "leftover receipts must be degraded"
    );

    let _ = fixture.audio_dir;
}

/// A project already at `Done` short-circuits before any I/O. The orchestrator
/// emits exactly `Started` + `Result { ok: true, payload.skipped == true }`;
/// no `Progress`, no `ChapterDone`.
#[tokio::test]
async fn done_project_short_circuits_with_skipped_payload() {
    let fixture = make_fixture(3).await;

    let mut project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    project.stage = ProjectStage::Done;
    fixture.store.put(&project).unwrap();

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let events = sink.events.lock().unwrap().clone();
    assert_eq!(events.len(), 2, "got {:?}", events);
    assert!(matches!(events[0], RecordedEvent::Started));
    match &events[1] {
        RecordedEvent::Result(true, payload) => {
            assert_eq!(payload["skipped"], serde_json::json!(true));
            assert_eq!(payload["reason"], serde_json::json!("already_done"));
        }
        other => panic!("expected Result(true, skipped); got {other:?}"),
    }
    assert!(!events
        .iter()
        .any(|e| matches!(e, RecordedEvent::ChapterDone { .. })));
    assert!(!events
        .iter()
        .any(|e| matches!(e, RecordedEvent::Progress(_))));

    let _ = fixture.audio_dir;
}

/// Done short-circuit fires before `resolve_audio_tracks`, so a project
/// pointing at a missing audio source still completes successfully when the
/// stage is `Done` — confirming the audio decode path is never reached.
#[tokio::test]
async fn done_project_skips_audio_decode_even_when_audio_missing() {
    let fixture = make_fixture(3).await;

    let mut project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    project.stage = ProjectStage::Done;
    project.sources.audio = Some(AudioSource::Folder(PathBuf::from(
        "/nonexistent/audio/folder/for/test",
    )));
    fixture.store.put(&project).unwrap();

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let events = sink.events.lock().unwrap().clone();
    assert!(matches!(
        events.last(),
        Some(RecordedEvent::Result(true, _))
    ));

    let _ = fixture.audio_dir;
}

/// A fresh `New` project, run end to end on the happy path, finishes at
/// `Done` with a stamped `last_transition_at`.
#[tokio::test]
async fn new_project_advances_through_lifecycle_stages_in_order() {
    let mut fixture = make_fixture(2).await;
    mock_collection(&mut fixture.server, 4242);
    mock_imports(&mut fixture.server, 2, 6000);

    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    assert_eq!(
        project.stage(),
        ProjectStage::New,
        "fresh project starts New"
    );

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    assert_eq!(project.stage(), ProjectStage::Done);
    assert!(project.last_transition_at.is_some());

    let _ = fixture.audio_dir;
}

/// Cover is uploaded after collection resolves, flag is persisted.
#[tokio::test]
async fn cover_uploaded_to_lingq_set_after_collection_create() {
    let mut fixture = make_fixture(1).await;
    mock_collection(&mut fixture.server, 777);
    mock_imports(&mut fixture.server, 1, 5000);

    // Write a tiny PNG-ish file so `cover_path.exists()` passes.
    let cover_file = fixture.audio_dir.path().join("cover.jpg");
    std::fs::write(&cover_file, b"\xff\xd8\xff\xe0cover-bytes").unwrap();

    // Probe cascade: probe1 → 404, probe2 → 404, probe3 → 200.
    let _p1 = fixture
        .server
        .mock("PATCH", "/api/v3/ja/collections/777/image/")
        .with_status(404)
        .expect(1)
        .create();
    let _p2 = fixture
        .server
        .mock("PATCH", "/api/v3/ja/collections/777/")
        .match_body(Matcher::Regex(r#"name="image""#.into()))
        .with_status(404)
        .expect(1)
        .create();
    let _p3 = fixture
        .server
        .mock("PATCH", "/api/v3/ja/collections/777/")
        .match_body(Matcher::Regex(r#"name="cover""#.into()))
        .with_status(200)
        .with_body("{}")
        .expect(1)
        .create();

    // Set cover_path and cover_use on the project.
    let mut project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    project.cover_path = Some(cover_file);
    project.cover_use = true;
    project.cover_uploaded_to_lingq = false;
    fixture.store.put(&project).unwrap();

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let after = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    assert!(
        after.cover_uploaded_to_lingq,
        "cover_uploaded_to_lingq must be true after successful upload"
    );
    let _ = fixture.audio_dir;
}

/// Headline invariant: `plan_preview`, called before any upload, lists
/// exactly the chapters the run then actually uploads.
#[tokio::test]
async fn plan_preview_matches_actual_uploads_for_happy_path() {
    let mut fixture = make_fixture(3).await;
    mock_collection(&mut fixture.server, 4242);
    mock_imports(&mut fixture.server, 3, 1000);

    let preview = plan_preview(fixture.store.as_ref(), &fixture.project_id)
        .await
        .expect("plan preview");
    assert!(
        !preview.is_empty(),
        "preview must not be empty before upload"
    );

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    let mut uploaded: Vec<usize> = project.receipts.iter().map(|r| r.chapter_index).collect();
    uploaded.sort();
    let mut previewed: Vec<usize> = preview.iter().map(|s| s.chapter_index).collect();
    previewed.sort();
    assert_eq!(
        previewed, uploaded,
        "preview step set must equal what the job actually uploaded"
    );

    let _ = fixture.audio_dir;
}

/// A skipped, not-yet-uploaded chapter with no mapping and no
/// `matcher_decision` recorded yet: `run_project_job` seeds its mapping by
/// auto-matching the FULL chapter set (3 chapters, 3 tracks — pairs cleanly)
/// before dropping the skip, then uploads the 2 eligible chapters.
/// `plan_preview` must resolve the same seeding decision instead of
/// auto-matching the already-reduced 2-chapter, 3-track eligible set, which
/// would read as a count mismatch and preview nothing.
#[tokio::test]
async fn plan_preview_matches_actual_uploads_with_a_skipped_chapter() {
    let mut fixture = make_fixture(3).await;
    mock_collection(&mut fixture.server, 4242);
    mock_imports(&mut fixture.server, 2, 2000);

    let mut project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    project.skipped_chapters = vec![ChapterId::from_order(1)];
    fixture.store.put(&project).unwrap();

    let preview = plan_preview(fixture.store.as_ref(), &fixture.project_id)
        .await
        .expect("plan preview");
    assert!(
        !preview.is_empty(),
        "a skip that still pairs cleanly must not preview as empty"
    );
    assert_eq!(preview.len(), 2, "one step per eligible chapter");

    let client = Arc::new(LingqClient::with_base_url(
        SecretString::new("test-key".into()),
        LanguageCode::new("ja").expect("valid lang"),
        fixture.server.url(),
    ));
    let mut sink = RecordingSink::default();
    run_project_job(
        fixture.store.clone(),
        client,
        fixture.project_id.clone(),
        CancellationToken::new(),
        &mut sink,
    )
    .await
    .expect("orchestrator run");

    let project = fixture.store.get(&fixture.project_id).unwrap().unwrap();
    let mut uploaded: Vec<usize> = project.receipts.iter().map(|r| r.chapter_index).collect();
    uploaded.sort();
    let mut previewed: Vec<usize> = preview.iter().map(|s| s.chapter_index).collect();
    previewed.sort();
    assert_eq!(
        previewed, uploaded,
        "preview must match what the job actually uploaded despite the skip"
    );

    let _ = fixture.audio_dir;
}
