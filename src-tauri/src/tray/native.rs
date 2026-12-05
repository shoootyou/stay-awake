use super::presentation::{TrayPresentation, TrayRoute};
use super::route::TraySink;
use crate::runtime;
use std::sync::{Arc, Mutex};

pub(crate) struct TrayImages {
    pub(crate) full: tauri::image::Image<'static>,
    pub(crate) dimmed: tauri::image::Image<'static>,
}

#[derive(Clone, Copy)]
pub(crate) enum TrayTint {
    Full,
    Dimmed,
}

pub(crate) fn tray_tint_for(icon: runtime::TrayIcon) -> TrayTint {
    match icon {
        runtime::TrayIcon::Active => TrayTint::Full,
        runtime::TrayIcon::Inactive | runtime::TrayIcon::Waiting => TrayTint::Dimmed,
    }
}

fn create_dimmed_icon(icon: &tauri::image::Image<'_>) -> tauri::image::Image<'static> {
    let mut dimmed = icon.rgba().to_vec();
    for alpha in dimmed.iter_mut().skip(3).step_by(4) {
        *alpha = (*alpha as f32 * 0.4) as u8;
    }
    tauri::image::Image::new_owned(dimmed, icon.width(), icon.height())
}

impl TrayImages {
    pub(crate) fn load() -> Result<Self, String> {
        let full = tauri::image::Image::from_bytes(include_bytes!("../../icons/tray-icon@2x.png"))
            .map_err(|error| error.to_string())?;
        let dimmed = create_dimmed_icon(&full);
        Ok(Self { full, dimmed })
    }
}

pub(crate) struct NativeTrayTargets {
    pub(crate) tray: tauri::tray::TrayIcon<tauri::Wry>,
    pub(crate) status_item: tauri::menu::MenuItem<tauri::Wry>,
    pub(crate) hint_item: tauri::menu::MenuItem<tauri::Wry>,
    pub(crate) mode_item: tauri::menu::MenuItem<tauri::Wry>,
    pub(crate) images: TrayImages,
}

pub(crate) trait TrayPaintTargets: Send + Sync {
    fn paint(&self, presentation: &TrayPresentation) -> Result<(), String>;
}

pub(crate) struct PaintMailbox {
    pending: Option<(TrayRoute, TrayPresentation)>,
    last_requested: Option<TrayPresentation>,
    scheduled: bool,
}

pub(crate) enum PaintQueueDecision {
    Coalesced,
    Enqueue,
}

pub(crate) fn queue_paint(
    mailbox: &mut PaintMailbox,
    route: TrayRoute,
    presentation: TrayPresentation,
) -> PaintQueueDecision {
    if route == TrayRoute::Tick && mailbox.last_requested.as_ref() == Some(&presentation) {
        return PaintQueueDecision::Coalesced;
    }
    mailbox.last_requested = Some(presentation.clone());
    mailbox.pending = Some((route, presentation));
    if mailbox.scheduled {
        PaintQueueDecision::Coalesced
    } else {
        mailbox.scheduled = true;
        PaintQueueDecision::Enqueue
    }
}

pub(crate) fn take_pending_paint(
    mailbox: &mut PaintMailbox,
) -> Option<(TrayRoute, TrayPresentation)> {
    mailbox.scheduled = false;
    mailbox.pending.take()
}

pub(crate) trait UiExecutor: Send + Sync {
    fn run_on_main_thread(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String>;
}

struct TauriUiExecutor(tauri::AppHandle);

impl UiExecutor for TauriUiExecutor {
    fn run_on_main_thread(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        self.0
            .run_on_main_thread(task)
            .map_err(|error| error.to_string())
    }
}

pub(crate) struct NativeTraySink {
    targets: Arc<dyn TrayPaintTargets>,
    mailbox: Arc<Mutex<PaintMailbox>>,
    executor: Arc<dyn UiExecutor>,
}

impl NativeTraySink {
    pub(crate) fn new(app: tauri::AppHandle, targets: NativeTrayTargets) -> Self {
        Self::new_with_ui(Arc::new(TauriUiExecutor(app)), Arc::new(targets))
    }

    /// Lets crate tests drive mailbox and paint failures without a native event loop.
    pub(crate) fn new_with_ui(
        executor: Arc<dyn UiExecutor>,
        targets: Arc<dyn TrayPaintTargets>,
    ) -> Self {
        Self {
            targets,
            mailbox: Arc::new(Mutex::new(PaintMailbox {
                pending: None,
                last_requested: None,
                scheduled: false,
            })),
            executor,
        }
    }

    pub(crate) fn apply_initial(&self, presentation: &TrayPresentation) -> Result<(), String> {
        let status_item = InitialStatusItem(&*self.targets);
        status_item.set_text(presentation)
    }
}

struct InitialStatusItem<'a>(&'a dyn TrayPaintTargets);

impl InitialStatusItem<'_> {
    fn set_text(&self, presentation: &TrayPresentation) -> Result<(), String> {
        self.0.paint(presentation)
    }
}

impl TrayPaintTargets for NativeTrayTargets {
    fn paint(&self, presentation: &TrayPresentation) -> Result<(), String> {
        let image = match tray_tint_for(presentation.icon) {
            TrayTint::Full => self.images.full.clone(),
            TrayTint::Dimmed => self.images.dimmed.clone(),
        };
        let mut errors = Vec::new();
        if let Err(error) = self.status_item.set_text(&presentation.menu_text) {
            errors.push(error.to_string());
        }
        if let Err(error) = self.hint_item.set_text(&presentation.hint_text) {
            errors.push(error.to_string());
        }
        if let Err(error) = self.mode_item.set_text(&presentation.mode_text) {
            errors.push(error.to_string());
        }
        if let Err(error) = self.tray.set_tooltip(Some(&presentation.tooltip)) {
            errors.push(error.to_string());
        }
        if let Err(error) = self.tray.set_icon(Some(image)) {
            errors.push(error.to_string());
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

impl TraySink for NativeTraySink {
    fn publish(&mut self, route: TrayRoute, presentation: &TrayPresentation) -> Result<(), String> {
        let decision = {
            let mut mailbox = self
                .mailbox
                .lock()
                .map_err(|_| "paint mailbox lock poisoned".to_owned())?;
            let _last_requested = &mailbox.last_requested;
            queue_paint(&mut mailbox, route, presentation.clone())
        };
        if matches!(decision, PaintQueueDecision::Coalesced) {
            return Ok(());
        }
        let mailbox = Arc::clone(&self.mailbox);
        let targets = Arc::clone(&self.targets);
        if let Err(error) = self.executor.run_on_main_thread(Box::new(move || {
            let frame = match mailbox.lock() {
                Ok(mut mailbox) => take_pending_paint(&mut mailbox),
                Err(_) => {
                    log::error!("paint mailbox lock poisoned");
                    None
                }
            };
            if let Some((_route, presentation)) = frame {
                if let Err(error) = targets.paint(&presentation) {
                    log::error!("tray paint failed: {error}");
                }
            }
        })) {
            if let Ok(mut mailbox) = self.mailbox.lock() {
                mailbox.scheduled = false;
            }
            return Err(error);
        }
        Ok(())
    }
}

/// Pure predicate: does this panic message describe the appindicator dynamic-library
/// load failure raised by `libappindicator-sys`? Matched on message text only — no
/// coupling to the library's private soname-search logic.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn is_appindicator_panic_message(message: &str) -> bool {
    message.contains("appindicator")
}

// @spec-handoff
// Interface: `fn is_appindicator_panic_message(message: &str) -> bool`
// Purpose: pure, testable predicate extracted from the Linux panic-hook diagnostic
//   (E4/D2) that decides whether a panic payload's message text refers to the
//   appindicator dynamic-library load failure raised by `libappindicator-sys`.
// Behavior:
//   - Case-sensitive substring match on `"appindicator"` (matches both
//     `ayatana-appindicator3` and `appindicator3` shapes, since both contain the substring).
//   - Returns `false` for unrelated panic messages.
// Edge cases:
//   - The real `libappindicator-sys` panic payload is a `String` built via format args
//     (not a `&'static str` literal) — the predicate itself is payload-type-agnostic
//     (it takes an already-downcast `&str`), but the caller (Task 2) must downcast
//     `String` first, `&str` second, per the RFC's verified payload shape. Covered by
//     `matches_when_payload_is_a_string_not_a_literal` below, which builds the input via
//     `format!()` to avoid the literal being folded into a `&'static str` by the compiler.
#[cfg(test)]
mod appindicator_panic_hook_tests {
    use super::*;

    #[test]
    fn matches_real_libappindicator_sys_panic_message() {
        let payload = "Failed to load ayatana-appindicator3 or appindicator3 dynamic library";
        assert!(is_appindicator_panic_message(payload));
    }

    #[test]
    fn does_not_match_unrelated_panic_message() {
        let payload = "index out of bounds: the len is 3 but the index is 5";
        assert!(!is_appindicator_panic_message(payload));
    }

    #[test]
    fn matches_when_payload_is_a_string_not_a_literal() {
        // Built via format! so the compiler can't fold this into a &'static str —
        // mirrors the real payload shape the RFC verified (a heap-allocated String
        // from libappindicator-sys's format-args panic, not a string literal).
        let lib_name = "ayatana-appindicator3";
        let payload: String = format!(
            "Failed to load {} or appindicator3 dynamic library",
            lib_name
        );
        assert!(is_appindicator_panic_message(payload.as_str()));
    }
}

/**
 * @spec-handoff
 * @interface tray_tint_for(icon: TrayIcon) -> TrayTint
 * @behavior
 *   - Active is full-strength and inactive or waiting tray states are alpha-dimmed.
 *
 * @edge-cases
 *   - The dimmer preserves RGB and image dimensions while multiplying alpha by 0.4.
 */
#[cfg(test)]
mod tray_icon_contract_tests {
    use super::*;

    #[test]
    fn only_the_active_icon_is_full_strength() {
        assert!(matches!(
            tray_tint_for(runtime::TrayIcon::Active),
            TrayTint::Full
        ));
        for icon in [runtime::TrayIcon::Inactive, runtime::TrayIcon::Waiting] {
            assert!(
                matches!(tray_tint_for(icon), TrayTint::Dimmed),
                "{icon:?} is dimmed"
            );
        }
    }

    #[test]
    fn dims_alpha_without_changing_rgb_or_image_dimensions() {
        let icon = tauri::image::Image::new_owned(vec![1, 2, 3, 255, 4, 5, 6, 100], 2, 1);
        let dimmed = create_dimmed_icon(&icon);
        assert_eq!(dimmed.rgba(), &[1, 2, 3, 102, 4, 5, 6, 40]);
        assert_eq!((dimmed.width(), dimmed.height()), (2, 1));
    }
}

#[cfg(test)]
mod mailbox_tests {
    use super::*;

    fn presentation(text: &str) -> TrayPresentation {
        TrayPresentation {
            status: runtime::TrayStatus::Active,
            menu_text: text.to_owned(),
            hint_text: format!("→ {text}"),
            mode_text: text.to_owned(),
            tooltip: text.to_owned(),
            icon: runtime::TrayIcon::Active,
        }
    }

    fn mailbox() -> PaintMailbox {
        PaintMailbox {
            pending: None,
            last_requested: None,
            scheduled: false,
        }
    }

    #[test]
    fn paint_mailbox_keeps_only_the_latest_frame_and_allows_a_follow_up_paint() {
        let mut mailbox = mailbox();
        assert!(matches!(
            queue_paint(&mut mailbox, TrayRoute::Tick, presentation("A")),
            PaintQueueDecision::Enqueue
        ));
        assert!(matches!(
            queue_paint(&mut mailbox, TrayRoute::Tick, presentation("B")),
            PaintQueueDecision::Coalesced
        ));
        let (_, first) = take_pending_paint(&mut mailbox).expect("the newest queued frame exists");
        assert_eq!(first.menu_text, "B");

        assert!(matches!(
            queue_paint(&mut mailbox, TrayRoute::LanguageChanged, presentation("C")),
            PaintQueueDecision::Enqueue
        ));
        let (_, second) =
            take_pending_paint(&mut mailbox).expect("a frame queued during paint remains pending");
        assert_eq!(second.menu_text, "C");
    }

    #[test]
    fn paint_mailbox_coalesces_unchanged_ticks_but_repaints_explicit_routes() {
        let mut mailbox = mailbox();
        let frame = presentation("active");
        assert!(matches!(
            queue_paint(&mut mailbox, TrayRoute::Tick, frame.clone()),
            PaintQueueDecision::Enqueue
        ));
        assert!(matches!(
            queue_paint(&mut mailbox, TrayRoute::Tick, frame.clone()),
            PaintQueueDecision::Coalesced
        ));
        take_pending_paint(&mut mailbox).expect("initial frame is pending");
        assert!(matches!(
            queue_paint(&mut mailbox, TrayRoute::Resume, frame),
            PaintQueueDecision::Enqueue
        ));
    }
}

#[cfg(test)]
mod tests {
    /*
     * @spec-handoff
     * @interface NativeTraySink::{apply_initial,publish}
     * @behavior
     *   - Native publication keeps only the latest pending frame and schedules UI work once.
     * @edge-cases
     *   - Unchanged ticks coalesce; explicit frames retry; enqueue failure clears scheduling state.
     */
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    struct FakeUiExecutor {
        tasks: Mutex<VecDeque<Box<dyn FnOnce() + Send>>>,
        fail_next_enqueue: AtomicBool,
    }

    impl FakeUiExecutor {
        fn run_next(&self) {
            self.tasks
                .lock()
                .expect("fake UI task lock")
                .pop_front()
                .expect("a UI task is queued")();
        }

        fn queued(&self) -> usize {
            self.tasks.lock().expect("fake UI task lock").len()
        }
    }

    impl UiExecutor for FakeUiExecutor {
        fn run_on_main_thread(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), String> {
            if self.fail_next_enqueue.swap(false, Ordering::AcqRel) {
                return Err("enqueue failed".to_owned());
            }
            self.tasks
                .lock()
                .expect("fake UI task lock")
                .push_back(task);
            Ok(())
        }
    }

    struct FakePaintTargets {
        frames: Mutex<Vec<TrayPresentation>>,
        fail_next_paint: AtomicBool,
    }

    impl TrayPaintTargets for FakePaintTargets {
        fn paint(&self, presentation: &TrayPresentation) -> Result<(), String> {
            self.frames
                .lock()
                .expect("fake paint lock")
                .push(presentation.clone());
            if self.fail_next_paint.swap(false, Ordering::AcqRel) {
                Err("paint failed".to_owned())
            } else {
                Ok(())
            }
        }
    }

    fn fake_presentation(text: &str) -> TrayPresentation {
        TrayPresentation {
            status: runtime::TrayStatus::Inactive,
            menu_text: text.to_owned(),
            hint_text: format!("→ {text}"),
            mode_text: text.to_owned(),
            tooltip: text.to_owned(),
            icon: runtime::TrayIcon::Inactive,
        }
    }

    #[test]
    fn native_sink_recovers_from_enqueue_failure_and_coalesces_deferred_paints() {
        let executor = Arc::new(FakeUiExecutor {
            tasks: Mutex::new(VecDeque::new()),
            fail_next_enqueue: AtomicBool::new(true),
        });
        let targets = Arc::new(FakePaintTargets {
            frames: Mutex::new(Vec::new()),
            fail_next_paint: AtomicBool::new(true),
        });
        let mut sink = NativeTraySink::new_with_ui(executor.clone(), targets.clone());
        let a = fake_presentation("A");
        let b = fake_presentation("B");
        let c = fake_presentation("C");

        assert_eq!(
            sink.publish(TrayRoute::Tick, &a),
            Err("enqueue failed".to_owned())
        );
        assert_eq!(
            executor.queued(),
            0,
            "a failed enqueue leaves no stale callback"
        );
        sink.publish(TrayRoute::Tick, &a)
            .expect("a later frame reschedules after enqueue failure");
        sink.publish(TrayRoute::Tick, &a)
            .expect("an unchanged tick is coalesced");
        sink.publish(TrayRoute::TrayToggle, &b)
            .expect("an explicit frame supersedes the pending tick");
        assert_eq!(
            executor.queued(),
            1,
            "publish returns without waiting for UI completion"
        );

        executor.run_next();
        assert_eq!(
            targets.frames.lock().expect("fake paint lock").as_slice(),
            std::slice::from_ref(&b),
            "only the latest queued frame is painted; setter failures do not reject it"
        );

        sink.publish(TrayRoute::Tick, &c)
            .expect("a publication after painting queues another callback");
        assert_eq!(
            executor.queued(),
            1,
            "a frame published after paint is not lost"
        );
        executor.run_next();
        assert_eq!(
            targets.frames.lock().expect("fake paint lock").as_slice(),
            &[b, c],
            "the later frame is painted after the earlier callback"
        );
    }

    #[test]
    fn apply_initial_paints_the_given_presentation_on_the_targets() {
        let executor = Arc::new(FakeUiExecutor {
            tasks: Mutex::new(VecDeque::new()),
            fail_next_enqueue: AtomicBool::new(false),
        });
        let targets = Arc::new(FakePaintTargets {
            frames: Mutex::new(Vec::new()),
            fail_next_paint: AtomicBool::new(false),
        });
        let sink = NativeTraySink::new_with_ui(executor.clone(), targets.clone());
        let initial = fake_presentation("initial");

        sink.apply_initial(&initial)
            .expect("the initial paint succeeds");

        assert_eq!(
            targets.frames.lock().expect("fake paint lock").as_slice(),
            std::slice::from_ref(&initial)
        );
        assert_eq!(executor.queued(), 0, "the initial paint is immediate");
    }
}
