use overfly_lib::win;

#[test]
fn windows_core_smoke_and_safety() {
    win::dpi::enable_per_monitor_v2_dpi();

    let vrect = win::dpi::virtual_screen_rect();
    assert!(vrect.width > 0 && vrect.height > 0);

    let safety = win::safety::SafetyController::global();
    safety.reset();
    let st = safety.state();
    assert!(!st.emergency_stopped);
    assert!(!st.human_paused);
    assert_eq!(st.self_pid, std::process::id());

    // Verify self-PID hard deny works
    assert!(safety
        .blocked_reason_for_target(std::process::id(), "overfly.exe", "Overfly")
        .is_some());

    // Verify emergency stop latches and resets cleanly
    safety.trigger_emergency_stop();
    assert!(safety.assert_can_act().is_err());
    safety.reset();

    // Window enumeration should always succeed even in headless / isolated desktops
    let windows = win::windows::list_windows().expect("list_windows failed");
    println!("Enumerated {} visible desktop windows", windows.len());

    // When running on an interactive desktop with visible windows, exercise live capture + UIA
    let is_ci = std::env::var_os("CI").is_some();
    if let Some(target) = windows
        .iter()
        .find(|w| w.blocked_reason.is_none() && !w.is_minimized)
    {
        match win::capture::capture_desktop(640, 72) {
            Ok(desktop_frame) => {
                assert!(desktop_frame.data_url.starts_with("data:image/jpeg;base64,"));
                assert!(desktop_frame.width > 0 && desktop_frame.height > 0);
            }
            Err(e) if is_ci => {
                println!("Skipping live desktop capture in headless CI session: {e}");
            }
            Err(e) => panic!("capture_desktop failed: {e}"),
        }

        match win::capture::capture_window(target.hwnd, 800, 72) {
            Ok(win_frame) => {
                assert!(win_frame.data_url.starts_with("data:image/jpeg;base64,"));
                let tree = win::uia::get_ui_tree(target.hwnd, 40, true).expect("get_ui_tree failed");
                println!(
                    "Live smoke verified on '{}' ({}): capture={}ms, uia={} controls in {}ms",
                    target.title,
                    target.exe_name,
                    win_frame.capture_ms,
                    tree.elements.len(),
                    tree.capture_ms
                );
            }
            Err(e) if is_ci => {
                println!("Skipping live window capture in headless CI session: {e}");
            }
            Err(e) => panic!("capture_window failed: {e}"),
        }
    } else {
        println!("Running in headless/isolated desktop session; live GUI capture assertions skipped.");
    }
}

#[test]
#[ignore = "Live end-to-end QA test against an external 'Overfly Live QA Target' window"]
fn live_end_to_end_win32_target_test() {
    use base64::Engine;

    win::dpi::enable_per_monitor_v2_dpi();
    win::overlay::ensure_overlay_thread();
    win::windows::start_foreground_tracker();

    let safety = win::safety::SafetyController::global();
    safety.reset();

    // 1. Live window discovery
    let windows = win::windows::list_windows().expect("list_windows failed");
    let target = windows
        .iter()
        .find(|w| w.title.contains("Overfly Live QA Target"))
        .expect("Could not find live 'Overfly Live QA Target' window");
    assert!(
        target.blocked_reason.is_none(),
        "Test target unexpectedly blocked: {:?}",
        target.blocked_reason
    );
    println!(
        "[1/6] list_windows PASS: found hwnd={} exe='{}' rect={}x{} at ({},{})",
        target.hwnd, target.exe_name, target.rect.width, target.rect.height, target.rect.x, target.rect.y
    );

    // 2. Live occluded-safe window capture (PrintWindow / WGC)
    let frame_before =
        win::capture::capture_window(target.hwnd, 960, 82).expect("capture_window (before) failed");
    assert!(frame_before.data_url.starts_with("data:image/jpeg;base64,"));
    assert!(frame_before.width > 0 && frame_before.height > 0);
    println!(
        "[2/6] capture_window PASS: method={} {}x{} in {}ms",
        frame_before.capture_method, frame_before.width, frame_before.height, frame_before.capture_ms
    );

    // 3. Live UI Automation tree walk
    let tree_before = win::uia::get_ui_tree(target.hwnd, 80, true).expect("get_ui_tree (before) failed");
    println!(
        "[3/6] get_ui_tree PASS: {} controls in {}ms\n{}",
        tree_before.elements.len(),
        tree_before.capture_ms,
        tree_before.formatted_tree
    );
    let btn = tree_before
        .elements
        .iter()
        .find(|e| e.name.contains("Run Action"))
        .expect("Button 'Run Action' not found in live UIA tree");
    let edit = tree_before
        .elements
        .iter()
        .find(|e| e.control_type == "Edit")
        .expect("Edit input not found in live UIA tree");

    // 3b. Live Set-of-Marks (SoM) compositing + ElementFromPoint + WindowFromPoint checks
    let (som_url, som_count) =
        win::som::render_som_frame(&frame_before, &tree_before.elements, 82)
            .expect("render_som_frame failed");
    assert!(som_count >= 2, "Expected at least 2 SoM tags, got {som_count}");
    if let Ok(som_out) = std::env::var("OVERFLY_LIVE_SOM_OUT") {
        let b64 = som_url.strip_prefix("data:image/jpeg;base64,").unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .expect("decode som base64");
        std::fs::write(&som_out, bytes).expect("write som jpg");
        println!("[3b/6] Saved live SoM-tagged JPEG ({som_count} tags) to {som_out}");
    }
    let located = win::uia::locate_cached_element(target.hwnd, btn.index)
        .expect("locate_cached_element failed");
    assert!(located.width > 10 && located.height > 10);
    let btn_cx = located.x + located.width / 2;
    let btn_cy = located.y + located.height / 2;
    let _ = win::windows::activate_window(target.hwnd).expect("activate_window failed");
    let accessible = win::windows::check_point_accessible(Some(target.hwnd), btn_cx, btn_cy)
        .expect("check_point_accessible failed");
    assert!(accessible.is_some());
    let pt_el = win::uia::inspect_point_element(btn_cx, btn_cy)
        .expect("inspect_point_element failed");
    println!(
        "[3c/6] ElementFromPoint PASS: ({btn_cx},{btn_cy}) -> {} {:?}",
        pt_el.control_type, pt_el.name
    );
    assert!(
        pt_el.name.contains("Run Action") || pt_el.control_type == "Button",
        "Unexpected ElementFromPoint result: {:?}",
        pt_el
    );

    // 4. Live capture-excluded anti-aliased vector overlay (Box + Circle + Arrow + Label)
    let shapes = vec![
        win::OverlayShape::Box {
            x: btn.rect.x,
            y: btn.rect.y,
            width: btn.rect.width.max(40),
            height: btn.rect.height.max(24),
            label: Some("1. Run Action".into()),
            color: Some("#38BDF8".into()),
        },
        win::OverlayShape::Circle {
            x: edit.rect.x + 24,
            y: edit.rect.y + 14,
            radius: 18.0,
            label: Some("2. Text Box".into()),
            color: Some("#38BDF8".into()),
        },
        win::OverlayShape::Arrow {
            from_x: btn.rect.x + 180,
            from_y: btn.rect.y + 16,
            to_x: btn.rect.x + btn.rect.width,
            to_y: btn.rect.y + 16,
            label: None,
            color: Some("#38BDF8".into()),
        },
        win::OverlayShape::Label {
            x: target.rect.x + 16,
            y: target.rect.y - 36,
            text: "Overfly V2 Vector HUD".into(),
            color: Some("#38BDF8".into()),
        },
    ];
    win::overlay::set_overlay_shapes(
        shapes,
        Some("OVERFLY V2 LIVE QA OVERLAY".into()),
        Some("guide"),
    )
    .expect("set_overlay_shapes failed");
    std::thread::sleep(std::time::Duration::from_millis(120));
    println!("[4/6] set_overlay_shapes PASS: tiny-skia + Segoe UI vector overlay active & capture-excluded");

    // 5. Live UIA InvokePattern click + ValuePattern text input
    let (_, _, invoked) =
        win::uia::invoke_or_locate_element(target.hwnd, btn.index).expect("invoke button failed");
    assert!(invoked, "Expected native UIA InvokePattern to click 'Run Action'");
    win::uia::set_element_value(target.hwnd, edit.index, "Overfly live test passed!".into())
        .expect("set_element_value failed");
    std::thread::sleep(std::time::Duration::from_millis(150));

    // Re-read live UIA tree to verify both state changes actually happened in the target app
    let tree_after = win::uia::get_ui_tree(target.hwnd, 80, false).expect("get_ui_tree (after) failed");
    assert!(
        tree_after.elements.iter().any(|e| e.name.contains("BUTTON_CLICKED_OK")),
        "Target window status label did not update after UIA button click! Tree:\n{}",
        tree_after.formatted_tree
    );
    assert!(
        tree_after
            .elements
            .iter()
            .any(|e| {
                e.control_type == "Edit"
                    && e.value
                        .as_deref()
                        .is_some_and(|v| v.contains("Overfly live test passed!"))
            }),
        "Target Edit control did not reflect typed value! Tree:\n{}",
        tree_after.formatted_tree
    );
    println!(
        "[5/6] Live Act PASS: clicked 'Run Action' -> STATUS: BUTTON_CLICKED_OK & typed into Edit box!"
    );

    // 6. Capture AFTER state (with overlay still excluded from capture) and save if requested
    let frame_after =
        win::capture::capture_window(target.hwnd, 960, 88).expect("capture_window (after) failed");
    assert_ne!(
        frame_before.frame_hash, frame_after.frame_hash,
        "Frame hash should change after live UI update!"
    );
    if let Ok(out_path) = std::env::var("OVERFLY_LIVE_CAPTURE_OUT") {
        let b64 = frame_after
            .data_url
            .strip_prefix("data:image/jpeg;base64,")
            .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .expect("decode jpeg base64");
        std::fs::write(&out_path, bytes).expect("write capture jpg");
        println!("[6/6] Saved live captured JPEG to {out_path}");
    }

    win::overlay::clear_overlay().expect("clear_overlay failed");
    println!("ALL 6 LIVE END-TO-END CHECKS PASSED!");
}
