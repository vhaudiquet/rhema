//! The steady-state render answers for the viewport, not the session:
//! the transcript's layout pass counts rows without keeping them, the
//! window pass clones only the rows the frame draws, and the wrap
//! cache holds across frames, so a warm frame's allocations must stay
//! flat however long the conversation runs. The count rides a
//! counting global allocator, which std offers no safe hook for; it
//! runs in this test binary alone and forwards every call to
//! `System` untouched. `println!` shows the numbers under
//! `--nocapture`, without them the assertion below is the contract.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
struct Counter;
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
#[global_allocator]
static GLOBAL: Counter = Counter;

use rhema::app::{App, AppSetup, Backend};
use rhema::store::{Config, MemoryStore};
use rhema_core::Session;
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

fn chat_app() -> App {
    let mut personal = rhema_config::Profile {
        model: Some("m".into()),
        ..rhema_config::Profile::default()
    };
    personal.upsert_instance(
        "google",
        rhema_config::ProviderInstance {
            provider: "google".into(),
            api_key: Some("k".into()),
            secret_ref: None,
            base_url: None,
            api: None,
            upstream: None,
        },
    );
    let config = Config {
        settings: rhema_config::Settings {
            profiles: BTreeMap::from([("personal".to_owned(), personal)]),
            ..rhema_config::Settings::default()
        },
        ..Default::default()
    };
    let mut app = App::new(AppSetup {
        store: Arc::new(MemoryStore::default()),
        checkpoint: None,
        sessions_base: None,
        config,
        backend: Some(Backend::Google {
            api_key: "k".into(),
        }),
        session: Session::default(),
        secrets: None,
        sandboxed: None,
        sandbox_machines: rhema::sandbox::SandboxMachines::default(),
        home: Some(
            rhema_bash::init::temp_dir("rhema-alloc-probe")
                .expect("the alloc-probe home provisions"),
        ),
        onboard: false,
        options: rhema::app::RunOptions {
            colors: rhema::palette::Palette::Rhema,
            theme: rhema::palette::ThemeKind::Dark,
            background: rhema::palette::Background::Rhema,
            m3_source: None,
            custom: None,
            icons: rhema::icons::Flavor::Unicode,
            cursor: rhema::cursor::CursorStyle::Default,
            scrollbar: true,
            thinking: rhema_core::request::ThinkingEffort::Default,
            profile: Some("personal".into()),
            workspace: PathBuf::from("."),
            max_steps: NonZeroU32::new(4).unwrap(),
            no_transcript: false,
            base_system: None,
            save: None,
        },
    })
    .unwrap();
    app.missing_tools.clear();
    app
}

#[test]
fn a_warm_frame_answers_for_the_viewport_alone() {
    let build = |pairs: usize| {
        let mut app = chat_app();
        for step in 0..pairs {
            app.transcript
                .push_user(&format!("prompt {step}"), Vec::new());
            app.transcript
                .push_notice(&format!("answer {step}: {}", "lorem ipsum ".repeat(12)));
        }
        app
    };
    let frame = |app: &mut App| {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| rhema::ui::render(app, f)).unwrap();
    };

    for pairs in [250usize, 2000] {
        let mut app = build(pairs);
        ALLOCS.store(0, Ordering::Relaxed);
        frame(&mut app);
        let cold = ALLOCS.load(Ordering::Relaxed);
        ALLOCS.store(0, Ordering::Relaxed);
        frame(&mut app);
        let warm = ALLOCS.load(Ordering::Relaxed);
        println!("{pairs} pairs: cold frame {cold} allocs, warm frame {warm} allocs");
        // The cold frame fills the wrap cache and may answer for the
        // whole session; the warm frame draws the same state through a
        // warm cache. 229 allocations as of this comment's writing,
        // the viewport's rows and the buffer diff, on a 60×20 backend:
        // the bound below has room to spare and still fails loudly if
        // per-frame work starts scaling with the transcript.
        assert!(
            warm < 4000,
            "{pairs} pairs: the warm frame allocated {warm}, it grew with the session"
        );
    }
}

/// A frame over a streamed transcript answers for the viewport alone
/// once the tokens stop. Streaming marks the tail block dirty in
/// place, and the render pass lifts the watermark when it re-draws
/// the block; without the lift, every frame after the turn re-parsed
/// the whole response, turns after it ended included.
#[test]
fn a_quiet_frame_after_streaming_answers_for_the_viewport_alone() {
    let mut app = chat_app();
    app.transcript.push_user("write a long essay", Vec::new());
    let token = "lorem ipsum dolor sit amet consectetur adipiscing elit\n";
    // A response that has grown to ~300 wrapped lines.
    for _ in 0..300 {
        app.transcript
            .apply(&rhema::events::OwnedEvent::TextDelta(token.into()));
    }
    use ratatui::{Terminal, backend::TestBackend};
    let frame = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal.draw(|f| rhema::ui::render(app, f)).unwrap();
    };
    frame(&mut app); // warm everything but the tail
    ALLOCS.store(0, Ordering::Relaxed);
    let start = std::time::Instant::now();
    app.transcript
        .apply(&rhema::events::OwnedEvent::TextDelta(token.into()));
    frame(&mut app);
    println!(
        "one token at 300 lines: {} allocs, {:?} (debug build)",
        ALLOCS.load(Ordering::Relaxed),
        start.elapsed()
    );
    // The next frame with no new token: the watermark lifted, the
    // viewport alone. `println!` shows the numbers under --nocapture;
    // the assertion is the contract.
    ALLOCS.store(0, Ordering::Relaxed);
    frame(&mut app);
    let quiet = ALLOCS.load(Ordering::Relaxed);
    println!("quiet frame after streaming: {quiet} allocs");
    assert!(
        quiet < 4000,
        "the quiet frame after streaming allocated {quiet}, the watermark never lifted"
    );
}
