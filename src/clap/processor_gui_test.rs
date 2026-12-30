// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

#[cfg(test)]
mod tests {
    use crate::clap::test_util::{self, StereoTestBuffers};
    use clack_host::prelude::*;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    /// A process-wide lock that must be held by any test that reads or writes `WAYLAND_DISPLAY`.
    /// Since all `#[test]` functions in a binary share the same process environment, mutation
    /// of env vars must be serialized to avoid interfering with parallel test threads.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct WaylandDisplayRestore(Option<std::ffi::OsString>);

    impl Drop for WaylandDisplayRestore {
        fn drop(&mut self) {
            match self.0.take() {
                // SAFETY: caller holds `ENV_LOCK` for the full scope including drop.
                Some(prev) => unsafe { std::env::set_var("WAYLAND_DISPLAY", prev) },
                // SAFETY: caller holds `ENV_LOCK` for the full scope including drop.
                None => unsafe { std::env::remove_var("WAYLAND_DISPLAY") },
            }
        }
    }

    /// Verifies that `is_api_supported` accepts all valid configurations and rejects invalid ones.
    ///
    /// Valid:
    ///   - X11 floating (plugin-managed top-level window)
    ///   - X11 embedded (native XEmbed; the definitive guarantee
    ///     is enforced in `set_parent`, which errors instead of downgrading)
    ///   - Wayland floating (only Wayland mode allowed by CLAP spec)
    ///
    /// Invalid:
    ///   - Wayland embedded (no XEmbed equivalent on Wayland — rejected by spec)
    ///   - WIN32 / COCOA (wrong OS)
    #[test]
    fn test_gui_is_api_supported_dual() {
        use clack_extensions::gui::{GuiApiType, GuiConfiguration, PluginGui};

        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let gui_ext = plugin_instance
            .plugin_handle()
            .get_extension::<PluginGui>()
            .expect("PluginGui extension not found");
        let handle = plugin_instance.plugin_handle();

        // ── X11 ─────────────────────────────────────────────────────────────
        assert!(
            gui_ext.is_api_supported(
                &handle,
                GuiConfiguration {
                    api_type: GuiApiType::X11,
                    is_floating: false
                }
            ),
            "X11 embedded must be supported (embed-at-creation)"
        );
        assert!(
            gui_ext.is_api_supported(
                &handle,
                GuiConfiguration {
                    api_type: GuiApiType::X11,
                    is_floating: true
                }
            ),
            "X11 floating must be supported"
        );

        // ── Wayland ──────────────────────────────────────────────────────────
        assert!(
            gui_ext.is_api_supported(
                &handle,
                GuiConfiguration {
                    api_type: GuiApiType::WAYLAND,
                    is_floating: true
                }
            ),
            "Wayland floating must be supported"
        );
        assert!(
            !gui_ext.is_api_supported(
                &handle,
                GuiConfiguration {
                    api_type: GuiApiType::WAYLAND,
                    is_floating: false
                }
            ),
            "Wayland embedded must NOT be supported (no XEmbed on Wayland)"
        );

        // ── Other platforms ──────────────────────────────────────────────────
        assert!(
            !gui_ext.is_api_supported(
                &handle,
                GuiConfiguration {
                    api_type: GuiApiType::WIN32,
                    is_floating: false
                }
            ),
            "WIN32 must not be supported on Linux"
        );
        assert!(
            !gui_ext.is_api_supported(
                &handle,
                GuiConfiguration {
                    api_type: GuiApiType::COCOA,
                    is_floating: false
                }
            ),
            "COCOA must not be supported on Linux"
        );
    }

    /// Verifies that `get_preferred_api` returns Wayland floating when `WAYLAND_DISPLAY` is set,
    /// and X11 floating when it is not set.
    #[test]
    fn test_gui_get_preferred_api_wayland_session() {
        use clack_extensions::gui::{GuiApiType, PluginGui};

        {
            let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let _restore = WaylandDisplayRestore(std::env::var_os("WAYLAND_DISPLAY"));
            // Ensure Wayland session is simulated.
            // SAFETY: process-environment mutation is confined to this test and serialized by `ENV_LOCK`; `_restore` restores the prior value before `_guard` drops.
            unsafe { std::env::set_var("WAYLAND_DISPLAY", "wayland-0") };

            let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
            let gui_ext = plugin_instance
                .plugin_handle()
                .get_extension::<PluginGui>()
                .expect("PluginGui extension not found");
            let handle = plugin_instance.plugin_handle();

            let pref = gui_ext
                .get_preferred_api(&handle)
                .expect("Preferred API must be Some in Wayland session");
            assert_eq!(
                pref.api_type,
                GuiApiType::WAYLAND,
                "Wayland session: preferred API must be Wayland"
            );
            assert!(
                pref.is_floating,
                "Wayland session: preferred mode must be floating"
            );
        }
    }

    /// Verifies that `get_preferred_api` returns X11 embedded when `WAYLAND_DISPLAY` is unset.
    #[test]
    fn test_gui_get_preferred_api_x11_session() {
        use clack_extensions::gui::{GuiApiType, PluginGui};

        {
            let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let _restore = WaylandDisplayRestore(std::env::var_os("WAYLAND_DISPLAY"));
            // Simulate pure X11 session.
            // SAFETY: process-environment mutation is confined to this test and serialized by `ENV_LOCK`; `_restore` restores the prior value before `_guard` drops.
            unsafe { std::env::remove_var("WAYLAND_DISPLAY") };

            let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
            let gui_ext = plugin_instance
                .plugin_handle()
                .get_extension::<PluginGui>()
                .expect("PluginGui extension not found");
            let handle = plugin_instance.plugin_handle();

            let pref = gui_ext
                .get_preferred_api(&handle)
                .expect("Preferred API must be Some in X11 session");
            assert_eq!(
                pref.api_type,
                GuiApiType::X11,
                "X11 session: preferred API must be X11"
            );
            assert!(
                !pref.is_floating,
                "X11 session: preferred mode must be embedded (native XEmbed)"
            );
        }
    }

    /// Tests the full GUI extension surface (size, resize, create) with the X11 floating path,
    /// the only X11 mode the plugin supports.
    #[test]
    fn test_gui_extension_x11() {
        use clack_extensions::gui::{GuiApiType, GuiConfiguration, GuiSize, PluginGui};

        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();

        let gui_ext = plugin_instance
            .plugin_handle()
            .get_extension::<PluginGui>()
            .expect("PluginGui extension not found");

        let handle = plugin_instance.plugin_handle();

        // 1. get_size
        let size = gui_ext.get_size(&handle).expect("Failed to get size");
        assert_eq!(size.width, 600);
        assert_eq!(size.height, crate::clap::gui::GUI_HEIGHT);

        // 2. can_resize
        assert!(!gui_ext.can_resize(&handle));

        // 3. set_size — accepted when dimensions match
        assert!(
            gui_ext
                .set_size(
                    &handle,
                    GuiSize {
                        width: 600,
                        height: crate::clap::gui::GUI_HEIGHT
                    }
                )
                .is_ok()
        );
        // 4. create accepts X11 embedded when a display is reachable, and
        //    rejects it (honestly, at create-time) when DISPLAY is
        //    unset (e.g. headless CI).
        {
            let has_display = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
            let created = gui_ext.create(
                &handle,
                GuiConfiguration {
                    api_type: GuiApiType::X11,
                    is_floating: false,
                },
            );
            assert_eq!(
                created.is_ok(),
                has_display,
                "create(X11 embedded) must succeed with a display and fail without one \
                 (create-time viability gate), got {created:?}"
            );
        }

        // 5. create succeeds with X11 floating
        assert!(
            gui_ext
                .create(
                    &handle,
                    GuiConfiguration {
                        api_type: GuiApiType::X11,
                        is_floating: true
                    },
                )
                .is_ok(),
            "create with X11 floating must succeed"
        );

        // 6. create succeeds with Wayland floating
        assert!(
            gui_ext
                .create(
                    &handle,
                    GuiConfiguration {
                        api_type: GuiApiType::WAYLAND,
                        is_floating: true
                    },
                )
                .is_ok(),
            "create with Wayland floating must succeed"
        );
    }

    #[test]
    fn test_ui_telemetry() {
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();

        let audio_config = PluginAudioConfiguration {
            sample_rate: 48000.0,
            min_frames_count: 512,
            max_frames_count: 512,
        };

        let model_dir = crate::clap::test_util::model_path("lstm.nam");

        let params = test_util::make_default_params(Some(model_dir));
        test_util::load_plugin_state(&mut plugin_instance, &params);

        // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
        let shared = unsafe { &*test_util::extract_shared(&mut plugin_instance) };

        // Check model name basename was updated
        {
            let name_guard = shared.cold.ui_model_name.lock().unwrap();
            assert_eq!(*name_guard, "lstm.nam");
        }

        let stopped_processor = plugin_instance.activate(|_, _| (), audio_config).unwrap();
        let mut started_processor = stopped_processor.start_processing().unwrap();

        shared
            .rt_to_ui
            .ui_peak_l
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        shared
            .rt_to_ui
            .ui_peak_r
            .store(0.0f32.to_bits(), Ordering::Relaxed);
        shared.rt_to_ui.ui_clipped.store(false, Ordering::Relaxed);

        let n = 512;
        let mut bufs = StereoTestBuffers::new(n, 1.5, 0.5);

        let mut input_channels = [bufs.in_l.as_mut_slice(), bufs.in_r.as_mut_slice()];
        let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                input_channels.iter_mut().map(InputChannel::constant),
            ),
        }]);

        let output_channels = [bufs.out_l.as_mut_slice(), bufs.out_r.as_mut_slice()];
        let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
        }]);

        let input_events = InputEvents::empty();
        let mut output_events = OutputEvents::from_buffer(&mut bufs.output_events_buffer);

        started_processor
            .process(
                &input_audio,
                &mut output_audio,
                &input_events,
                &mut output_events,
                None,
                None,
            )
            .unwrap();

        // Verify peaks are greater than 0.0
        let peak_l = f32::from_bits(shared.rt_to_ui.ui_peak_l.load(Ordering::Relaxed));
        let peak_r = f32::from_bits(shared.rt_to_ui.ui_peak_r.load(Ordering::Relaxed));
        assert!(peak_l > 0.0, "peak_l was: {}", peak_l);
        assert!(peak_r > 0.0, "peak_r was: {}", peak_r);

        // Dual-mono: the R channel diverges from L through the model and clips
        // (measured peak_r ~ 2.38 > 1.0 with this fixture), so ui_clipped must be set.
        // Lean mode mirrors L onto R (peak stays ~0.51), so no clip is expected.
        let clipped = shared.rt_to_ui.ui_clipped.load(Ordering::Relaxed);
        assert!(
            clipped,
            "ui_clipped should be true (stereo channel output exceeds 1.0)"
        );
    }

    #[test]
    fn test_gui_load_error_null_byte_safety() {
        use crate::clap::plugin::shared::{ModelRequestOrigin, PendingModelRequest};
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();

        // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
        let shared = unsafe { &*test_util::extract_shared(&mut plugin_instance) };

        let path_with_null = PathBuf::from("invalid_model\0name.nam");
        if let Ok(mut pending_guard) = shared.cold.pending_model_requests.lock() {
            pending_guard.push_back(PendingModelRequest {
                path: path_with_null,
                origin: ModelRequestOrigin::Gui,
            });
        }
        // the dialog was open when the picker result was enqueued;
        // housekeeping consumes it and ends idle (spinner only during the load).
        shared.cold.ui_dialog_open.store(true, Ordering::Relaxed);

        test_util::drain_async_model_loading(&mut plugin_instance, shared);

        assert!(!shared.cold.ui_dialog_open.load(Ordering::Relaxed));
        assert!(!shared.cold.ui_loading.load(Ordering::Relaxed));
        assert!(shared.cold.ui_load_error.load(Ordering::Relaxed));
    }

    #[test]
    fn test_c_string_null_byte_sanitization() {
        use std::ffi::CString;
        let err_msg = "Model load failed: file\0name.nam not found";
        let err_str = format!("NAM-Plug: Failed to load model from GUI: {}", err_msg);
        let sanitized_err = err_str.replace('\0', " ");
        let msg = CString::new(sanitized_err);
        assert!(msg.is_ok(), "Sanitized CString creation should succeed");
    }

    /// Loading a .nam file that fails to build should:
    /// 1. Show an error to the user (ui_load_error = true)
    /// 2. NOT swap the active model (model_load_counter unchanged)
    #[test]
    fn test_gui_load_model_build_failed() {
        use crate::clap::plugin::shared::{ModelRequestOrigin, PendingModelRequest};
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
        let shared = unsafe { &*test_util::extract_shared(&mut plugin_instance) };

        let invalid_path = test_util::tmp_path("gui_invalid.nam");
        let _invalid_guard = test_util::TempCleanupGuard::new(invalid_path.clone());
        test_util::write_invalid_model_fixture(&invalid_path);

        if let Ok(mut pending_guard) = shared.cold.pending_model_requests.lock() {
            pending_guard.push_back(PendingModelRequest {
                path: invalid_path,
                origin: ModelRequestOrigin::Gui,
            });
        }
        // the spinner (`ui_loading`) only follows the actual
        // `load_model` inside housekeeping — the dialog-open flag is separate.
        shared.cold.ui_dialog_open.store(true, Ordering::Relaxed);

        test_util::drain_async_model_loading(&mut plugin_instance, shared);

        assert!(!shared.cold.ui_dialog_open.load(Ordering::Relaxed));
        assert!(!shared.cold.ui_loading.load(Ordering::Relaxed));
        assert!(
            shared.cold.ui_load_error.load(Ordering::Relaxed),
            "Expected ui_load_error to be set when model build fails"
        );
        assert_eq!(
            shared.cold.model_load_counter.load(Ordering::Relaxed),
            0,
            "model_load_counter should not increment for failed model build"
        );
    }

    // ══════════════════════════════════════════════════════════════════════
    // Headless GUI lifecycle + clipboard tests
    // ══════════════════════════════════════════════════════════════════════

    /// Verifies the full floating window lifecycle in a headless X11
    /// environment (Xvfb): create → set_transient → destroy.
    ///
    /// Requires `DISPLAY` to be set to a running X11 display server
    /// (e.g., `Xvfb :99 -screen 0 1024x768x24 &` and `export DISPLAY=:99`).
    ///
    /// The floating window path (`is_floating: true`) is used because it does
    /// not require a parent window handle from the host — it creates its own
    /// top-level window via Slint's event loop on a background thread.
    ///
    /// Note: `show()` and `hide()` are NOT called here; `set_transient()` already
    /// maps the window on the GUI thread and `destroy()` exercises the teardown
    /// path. The FSM `show → hide` transitions are covered separately by the
    /// headless lifecycle integration tests.
    #[cfg(feature = "gui-x11")]
    #[test]
    #[ignore = "requires dedicated X11 display server and mutates process environment"]
    fn gui_x11_headless_floating_window_lifecycle() {
        assert!(
            std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()),
            "DISPLAY environment variable not set. \
             Start Xvfb first: Xvfb :99 -screen 0 1024x768x24 &; export DISPLAY=:99"
        );

        // SAFETY: Setting environment variables in a single-threaded test is safe.
        unsafe {
            std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
            std::env::set_var("GALLIUM_DRIVER", "llvmpipe");
        }

        use clack_extensions::gui::{GuiApiType, GuiConfiguration, PluginGui, Window};

        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();

        let gui_ext = plugin_instance
            .plugin_handle()
            .get_extension::<PluginGui>()
            .expect("PluginGui extension not found");

        let handle = plugin_instance.plugin_handle();

        let float_config = GuiConfiguration {
            api_type: GuiApiType::X11,
            is_floating: true,
        };
        assert!(
            gui_ext.is_api_supported(&handle, float_config),
            "X11 floating must be supported"
        );

        // 1. Create GUI resources
        assert!(
            gui_ext.create(&handle, float_config).is_ok(),
            "GUI create() must succeed"
        );

        // 2. Open floating window — spawns background "nam-slint-gui" thread with
        //    slint::run_event_loop(), waits for initialization (up to 2 seconds).
        //    The host window handle is intentionally not dereferenced by the
        //    floating path: `set_transient` creates a plugin-owned top-level
        //    window and never reparents into the host (embedded X11 is a
        //    separate `set_parent` negotiation). Passing a dummy
        //    handle is therefore safe.
        // SAFETY: The dummy window handle is not dereferenced by the plugin.
        let result = unsafe {
            gui_ext.set_transient(
                &handle,
                Window::from_generic_ptr(GuiApiType::X11, std::ptr::null_mut()),
            )
        };
        assert!(
            result.is_ok(),
            "set_transient() must succeed — floating window creation; got: {result:?}"
        );

        // Window is now open and visible on a background thread.
        // Let it render a frame.
        std::thread::sleep(std::time::Duration::from_millis(500));

        // Destroy — tears down resources, joins window thread via reaper
        gui_ext.destroy(&handle);

        eprintln!("  ✓ GUI floating window lifecycle: create → set_transient → destroy");
    }

    /// Verifies that `arboard` clipboard operations succeed under Xvfb.
    ///
    /// Tests `Clipboard::new()` (X11 connection via `$DISPLAY`) and
    /// `set_text()` (atom-level text storage).  This ensures the clipboard
    /// integration — used by the status-bar diagnostic-copy button — is
    /// compatible with headless CI environments.
    #[cfg(feature = "gui-x11")]
    #[test]
    #[ignore = "requires dedicated X11 display server connection"]
    fn gui_x11_headless_clipboard_works() {
        assert!(
            std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()),
            "DISPLAY environment variable not set. \
             Start Xvfb first: Xvfb :99 -screen 0 1024x768x24 &; export DISPLAY=:99"
        );

        use arboard::Clipboard;

        let mut clipboard =
            Clipboard::new().expect("arboard::Clipboard::new() must succeed with X11 display");

        let test_text = "nam-plug diagnostic test — headless clipboard";
        clipboard
            .set_text(test_text)
            .expect("set_text() must succeed");

        // Verify we can re-open and get the text we just set
        let mut verify = Clipboard::new().expect("Re-opening clipboard must succeed");
        let retrieved = verify.get_text().expect("get_text() must succeed");
        assert_eq!(
            retrieved, test_text,
            "Clipboard get_text must match set_text"
        );

        // Cleanup — clear clipboard
        clipboard
            .set_text("")
            .expect("Clear clipboard must succeed");

        eprintln!("  ✓ Clipboard: X11 connection + set/get round-trip succeeded");
    }
}
