//! Localhost-only (`127.0.0.1`) TCP JSON-RPC 2.0 test automation server.
//!
//! Active ONLY when `LUTT_BG_PLAYTEST=1` and `LUTT_TEST_CONTROL_PORT` is set.
//! Exposes core readiness (`ping`, `get_status`, `get_aob_details`) and input
//! input remapper / look-invert / accessibility / glyph-sync / UI preview methods
//! so automated verification harnesses can drive & inspect everything without OS focus steal.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lutt_protocol::config::{CutsceneSkipInputMode, HoldToggleMode, PromptPlatform, SprintMode};
use lutt_protocol::input_conflict::{ActionSlot, BindCheck, DeviceSlot, ImcContext};
use lutt_protocol::messages::{
    AdjustmentRawData, AnimMontageId, CheatAction, CutsceneSkipMode, DecorationRecord, FlightMode,
    HeldItemKind, LobbyPrivacy, OutfitSlot, PurchaseKind, TravelMode, TutBarnStageKind,
    UserAdjustmentType,
};
use lutt_protocol::{Guid, PeerId, HOST_PEER_ID};

use crate::boot::{self, StatusView};
use crate::input::{self, remap_ui};
use crate::logger;
use crate::sync;
use crate::ui;

/// Start the background localhost TCP JSON-RPC server thread on `127.0.0.1:<port>`.
pub fn spawn_server(port: u16, shutdown: &'static AtomicBool) -> Result<SocketAddr, String> {
    let bind_addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = TcpListener::bind(bind_addr)
        .map_err(|e| format!("failed to bind JSON-RPC on {bind_addr}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("failed to read local_addr: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("failed to set nonblocking: {e}"))?;

    std::thread::Builder::new()
        .name("lutt-jsonrpc".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_accept_loop(listener, shutdown);
            }));
        })
        .map_err(|e| format!("failed to spawn JSON-RPC thread: {e}"))?;

    Ok(local_addr)
}

fn run_accept_loop(listener: TcpListener, shutdown: &AtomicBool) {
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                handle_client(stream);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                logger::warn("RPC", &format!("accept error={e}"));
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn handle_client(mut stream: TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(8)));

    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let response = dispatch_json_rpc_line(trimmed, &boot::snapshot_status());
                if stream.write_all(response.as_bytes()).is_err()
                    || stream.write_all(b"\n").is_err()
                    || stream.flush().is_err()
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Dispatch a single JSON-RPC 2.0 request line and return the compact JSON response.
pub fn dispatch_json_rpc_line(raw: &str, status: &StatusView) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return json_rpc_error("null", -32700, "Parse error: expected JSON object");
    }

    let id_json = extract_json_id(trimmed).unwrap_or_else(|| "null".to_string());
    let Some(method) = extract_json_string_field(trimmed, "method") else {
        return json_rpc_error(&id_json, -32600, "Invalid Request: missing string 'method'");
    };

    let params = extract_params_slice(trimmed);

    match method.as_str() {
        "ping" => {
            let result = format!(
                "{{\"pong\":true,\"pid\":{},\"uptime_ms\":{},\"bg_playtest\":{}}}",
                status.pid, status.uptime_ms, status.bg_playtest
            );
            json_rpc_ok(&id_json, &result)
        }
        "get_status" => json_rpc_ok(&id_json, &serialize_status_json(status)),
        "get_perf_telemetry" | "get_tick_telemetry" => {
            let reset = extract_json_bool_field(params, "reset").unwrap_or(false);
            let body = serialize_perf_telemetry_json(reset);
            json_rpc_ok(&id_json, &body)
        }
        "reset_perf_telemetry" | "reset_tick_telemetry" => {
            boot::reset_tick_perf();
            json_rpc_ok(&id_json, "{\"ok\":true,\"reset\":true}")
        }
        "get_aob_details" => json_rpc_ok(&id_json, &serialize_aob_details_json(status)),
        "get_input_status" => json_rpc_ok(&id_json, &input::serialize_input_status_json()),
        "get_ui_status" => json_rpc_ok(&id_json, &remap_ui::snapshot_ui_json()),
        "set_prompt_platform" => {
            let Some(raw_p) = extract_json_string_field(params, "platform") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'platform'");
            };
            let Some(plat) = parse_prompt_platform(&raw_p) else {
                return json_rpc_error(&id_json, -32602, &format!("Invalid platform: {raw_p}"));
            };
            match input::set_prompt_platform(plat) {
                Ok(_) => json_rpc_ok(&id_json, &input::serialize_input_status_json()),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "set_nintendo_ab_swap" => {
            let Some(enabled) = extract_json_bool_field(params, "enabled") else {
                return json_rpc_error(&id_json, -32602, "Missing bool param 'enabled'");
            };
            match input::set_nintendo_ab_swap(enabled) {
                Ok(_) => json_rpc_ok(&id_json, &input::serialize_input_status_json()),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "set_look_invert" => {
            let mut look = input::get_config_snapshot().look;
            if let Some(v) = extract_json_bool_field(params, "mouse_invert_y") {
                look.mouse_invert_y = v;
            }
            if let Some(v) = extract_json_bool_field(params, "mouse_invert_x") {
                look.mouse_invert_x = v;
            }
            if let Some(v) = extract_json_bool_field(params, "controller_invert_y") {
                look.controller_invert_y = v;
            }
            if let Some(v) = extract_json_bool_field(params, "controller_invert_x") {
                look.controller_invert_x = v;
            }
            if let Some(v) = extract_json_bool_field(params, "invert_25d_stick_cursor") {
                look.invert_25d_stick_cursor = v;
            }
            match input::set_look_invert(look) {
                Ok(_) => json_rpc_ok(&id_json, &input::serialize_input_status_json()),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "set_accessibility" => {
            let mut acc = input::get_config_snapshot().accessibility;
            if let Some(s) = extract_json_string_field(params, "sprint_mode") {
                match s.to_ascii_lowercase().as_str() {
                    "hold" => acc.sprint_mode = SprintMode::Hold,
                    "toggle" => acc.sprint_mode = SprintMode::Toggle,
                    "toggleautostop" | "toggle_auto_stop" => {
                        acc.sprint_mode = SprintMode::ToggleAutoStop
                    }
                    _ => return json_rpc_error(&id_json, -32602, &format!("Invalid sprint_mode: {s}")),
                }
            }
            if let Some(s) = extract_json_string_field(params, "aim_mode") {
                match parse_hold_toggle(&s) {
                    Some(m) => acc.aim_mode = m,
                    None => return json_rpc_error(&id_json, -32602, &format!("Invalid aim_mode: {s}")),
                }
            }
            if let Some(s) = extract_json_string_field(params, "tips_mode") {
                match parse_hold_toggle(&s) {
                    Some(m) => acc.tips_mode = m,
                    None => return json_rpc_error(&id_json, -32602, &format!("Invalid tips_mode: {s}")),
                }
            }
            if let Some(s) = extract_json_string_field(params, "cutscene_skip_mode") {
                match s.to_ascii_lowercase().as_str() {
                    "hold" => acc.cutscene_skip_mode = CutsceneSkipInputMode::Hold,
                    "singlepress" | "single_press" | "single" => {
                        acc.cutscene_skip_mode = CutsceneSkipInputMode::SinglePress
                    }
                    _ => {
                        return json_rpc_error(
                            &id_json,
                            -32602,
                            &format!("Invalid cutscene_skip_mode: {s}"),
                        )
                    }
                }
            }
            if let Some(v) = extract_json_f32_field(params, "scissor_hold_seconds") {
                acc.scissor_hold_seconds = v;
            }
            if let Some(v) = extract_json_bool_field(params, "throw_adjust_toggle") {
                acc.throw_adjust_toggle = v;
            }
            if let Some(v) = extract_json_bool_field(params, "auto_swap_conflicts") {
                acc.auto_swap_conflicts = v;
            }
            match input::set_accessibility(acc) {
                Ok(_) => json_rpc_ok(&id_json, &input::serialize_input_status_json()),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "check_bind" => {
            let slot = match parse_action_slot(params) {
                Ok(s) => s,
                Err(msg) => return json_rpc_error(&id_json, -32602, &msg),
            };
            let new_key = extract_json_opt_string_field(params, "new_key").flatten();
            let check = input::check_bind(&slot, new_key.as_deref());
            json_rpc_ok(&id_json, &serialize_bind_check_json(&check))
        }
        "apply_bind" => {
            let slot = match parse_action_slot(params) {
                Ok(s) => s,
                Err(msg) => return json_rpc_error(&id_json, -32602, &msg),
            };
            let new_key = extract_json_opt_string_field(params, "new_key").flatten();
            let swap = extract_json_bool_field(params, "swap_on_conflict").unwrap_or(false);
            match input::apply_bind(slot, new_key, swap) {
                Ok(res) => {
                    let swapped_json: Vec<String> =
                        res.swapped_with.iter().map(serialize_action_slot_json).collect();
                    let body = format!(
                        "{{\"applied\":{},\"check\":{},\"swapped_with\":[{}],\"input_status\":{}}}",
                        res.applied,
                        serialize_bind_check_json(&res.check),
                        swapped_json.join(","),
                        input::serialize_input_status_json()
                    );
                    json_rpc_ok(&id_json, &body)
                }
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "reset_category" => {
            let Some(cat_s) = extract_json_string_field(params, "category") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'category'");
            };
            let Some(cat) = remap_ui::parse_action_category(&cat_s) else {
                return json_rpc_error(&id_json, -32602, &format!("Invalid category: {cat_s}"));
            };
            match input::reset_category(cat) {
                Ok(_) => json_rpc_ok(&id_json, &input::serialize_input_status_json()),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "reset_all_defaults" => match input::reset_all_defaults() {
            Ok(_) => json_rpc_ok(&id_json, &input::serialize_input_status_json()),
            Err(e) => json_rpc_error(&id_json, -32000, &e),
        },
        "trigger_full_sync" => match input::trigger_full_sync() {
            Ok(_) => json_rpc_ok(&id_json, &input::serialize_input_status_json()),
            Err(e) => json_rpc_error(&id_json, -32000, &e),
        },
        "simulate_accessibility_event" => {
            let Some(kind) = extract_json_string_field(params, "kind") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'kind'");
            };
            let Some(pressed) = extract_json_bool_field(params, "pressed") else {
                return json_rpc_error(&id_json, -32602, "Missing bool param 'pressed'");
            };
            let idle_secs = extract_json_f32_field(params, "idle_secs").unwrap_or(0.0);
            let snap = input::simulate_accessibility_event(&kind, pressed, idle_secs);
            let body = format!(
                "{{\"sprint_active\":{},\"aim_active\":{},\"tips_active\":{},\"throw_adjust_active\":{},\"suppressed_events\":{},\"rewritten_events\":{},\"context_resets\":{}}}",
                snap.sprint_active,
                snap.aim_active,
                snap.tips_active,
                snap.throw_adjust_active,
                snap.suppressed_events,
                snap.rewritten_events,
                snap.context_resets
            );
            json_rpc_ok(&id_json, &body)
        }
        "open_remapper_modal" => match remap_ui::open_remapper_modal() {
            Ok(state) => json_rpc_ok(
                &id_json,
                &format!(
                    "{{\"ok\":true,\"state\":{},\"ui\":{}}}",
                    json_str(&state),
                    remap_ui::snapshot_ui_json()
                ),
            ),
            Err(e) => json_rpc_error(&id_json, -32000, &e),
        },
        "close_remapper_modal" => match remap_ui::close_remapper_modal() {
            Ok(state) => json_rpc_ok(
                &id_json,
                &format!(
                    "{{\"ok\":true,\"state\":{},\"ui\":{}}}",
                    json_str(&state),
                    remap_ui::snapshot_ui_json()
                ),
            ),
            Err(e) => json_rpc_error(&id_json, -32000, &e),
        },
        "set_ui_preview_state" => {
            let diagram = extract_json_string_field(params, "diagram");
            let category = extract_json_string_field(params, "category");
            let hover_key = extract_json_string_field(params, "hover_key");
            let mode = extract_json_string_field(params, "mode");
            let conflict_key = extract_json_string_field(params, "conflict_key");
            match remap_ui::set_ui_preview_state(
                diagram.as_deref(),
                category.as_deref(),
                hover_key.as_deref(),
                mode.as_deref(),
                conflict_key.as_deref(),
            ) {
                Ok(state) => json_rpc_ok(
                    &id_json,
                    &format!(
                        "{{\"ok\":true,\"state\":{},\"ui\":{}}}",
                        json_str(&state),
                        remap_ui::snapshot_ui_json()
                    ),
                ),
                Err(e) => json_rpc_error(&id_json, -32602, &e),
            }
        }
        // --- Co-op UI, Transport & Save Isolation RPCs ---
        "get_coop_status" => json_rpc_ok(&id_json, &ui::snapshot_coop_status_json()),
        "get_save_isolation_status" => json_rpc_ok(&id_json, &sync::status_json()),
        "coop_list_slots" => match sync::list_slots() {
            Ok(slots) => {
                let body = serde_json::to_string(&slots).unwrap_or_else(|_| "[]".to_string());
                json_rpc_ok(&id_json, &format!("{{\"ok\":true,\"slots\":{body}}}"))
            }
            Err(e) => json_rpc_error(&id_json, -32000, &e.to_string()),
        },
        "coop_create_slot" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(cid) = v.get("campaign_id").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'campaign_id'");
            };
            let name = v.get("display_name").and_then(|x| x.as_str()).unwrap_or(cid);
            let host_id = v.get("host_steam_id").and_then(|x| x.as_u64()).unwrap_or(0);
            match sync::create_slot(cid, name, host_id) {
                Ok(meta) => {
                    let mj = serde_json::to_string(&meta).unwrap_or_else(|_| "{}".to_string());
                    json_rpc_ok(&id_json, &format!("{{\"ok\":true,\"slot\":{mj}}}"))
                }
                Err(e) => json_rpc_error(&id_json, -32000, &e.to_string()),
            }
        }
        "coop_clone_solo_slot" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(cid) = v.get("campaign_id").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'campaign_id'");
            };
            let name = v.get("display_name").and_then(|x| x.as_str()).unwrap_or("");
            let host_id = v.get("host_steam_id").and_then(|x| x.as_u64()).unwrap_or(0);
            match sync::clone_solo_to_slot(cid, name, host_id) {
                Ok(meta) => {
                    let mj = serde_json::to_string(&meta).unwrap_or_else(|_| "{}".to_string());
                    json_rpc_ok(&id_json, &format!("{{\"ok\":true,\"slot\":{mj}}}"))
                }
                Err(e) => json_rpc_error(&id_json, -32000, &e.to_string()),
            }
        }
        "coop_delete_slot" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(cid) = v.get("campaign_id").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'campaign_id'");
            };
            match sync::delete_slot(cid) {
                Ok(deleted) => json_rpc_ok(&id_json, &format!("{{\"ok\":true,\"deleted\":{deleted}}}")),
                Err(e) => json_rpc_error(&id_json, -32000, &e.to_string()),
            }
        }
        "coop_enter_slot" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(cid) = v.get("campaign_id").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'campaign_id'");
            };
            match sync::enter_coop_campaign(cid) {
                Ok(target) => json_rpc_ok(
                    &id_json,
                    &format!(
                        "{{\"ok\":true,\"campaign_id\":{},\"rel_prefix\":{},\"user_options_grafted\":{},\"save_isolation\":{}}}",
                        json_str(&target.campaign_id),
                        json_str(&target.rel_prefix),
                        target.user_options_grafted,
                        sync::status_json()
                    ),
                ),
                Err(e) => json_rpc_error(&id_json, -32000, &e.to_string()),
            }
        }
        "coop_leave_slot" => match sync::leave_coop_campaign(boot::engine_globals()) {
            Ok(rep) => json_rpc_ok(
                &id_json,
                &format!(
                    "{{\"ok\":true,\"was_active\":{},\"flushed_game_instance\":{},\"flushed_decorations\":{},\"save_isolation\":{}}}",
                    rep.was_active,
                    rep.flushed_game_instance,
                    rep.flushed_decorations,
                    sync::status_json()
                ),
            ),
            Err(e) => json_rpc_error(&id_json, -32000, &e.to_string()),
        },
        "coop_flush_slot" => match sync::flush_active_slot(boot::engine_globals()) {
            Ok(det) => json_rpc_ok(
                &id_json,
                &format!(
                    "{{\"ok\":true,\"flushed_game_instance\":{},\"flushed_decorations\":{},\"save_isolation\":{}}}",
                    det.flushed_game_instance,
                    det.flushed_decorations,
                    sync::status_json()
                ),
            ),
            Err(e) => json_rpc_error(&id_json, -32000, &e.to_string()),
        },
        "open_main_coop_modal" => {
            let view = extract_json_string_field(params, "view");
            match ui::rpc_open_main_modal(view.as_deref()) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32602, &e),
            }
        }
        "close_main_coop_modal" => match ui::rpc_close_main_modal() {
            Ok(body) => json_rpc_ok(&id_json, &body),
            Err(e) => json_rpc_error(&id_json, -32000, &e),
        },
        "open_pause_coop_modal" => {
            let tab = extract_json_string_field(params, "tab");
            match ui::rpc_open_pause_modal(tab.as_deref()) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32602, &e),
            }
        }
        "close_pause_coop_modal" => match ui::rpc_close_pause_modal() {
            Ok(body) => json_rpc_ok(&id_json, &body),
            Err(e) => json_rpc_error(&id_json, -32000, &e),
        },
        "coop_click_widget" => {
            let Some(role) = extract_json_string_field(params, "role") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'role'");
            };
            let arg = extract_json_string_field(params, "arg");
            match ui::rpc_click_coop_widget(&role, arg.as_deref()) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "remap_click_widget" => {
            let Some(role) = extract_json_string_field(params, "role") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'role'");
            };
            match remap_ui::click_remap_widget(&role) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_set_join_input" => {
            let Some(text) = extract_json_string_field(params, "text") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'text'");
            };
            match ui::rpc_set_join_input(&text) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_set_lan_port_input" => {
            let Some(text) = extract_json_string_field(params, "text") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'text'");
            };
            match ui::rpc_set_lan_port_input(&text) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "set_coop_config" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let mut patch = ui::CoopConfigPatch::default();
            if let Some(n) = v.get("max_players").and_then(|x| x.as_u64()) {
                patch.max_players = Some(n.min(u8::MAX as u64) as u8);
            }
            if let Some(s) = v.get("lobby_privacy").and_then(|x| x.as_str()) {
                match parse_lobby_privacy(s) {
                    Some(p) => patch.lobby_privacy = Some(p),
                    None => return json_rpc_error(&id_json, -32602, &format!("Invalid lobby_privacy: {s}")),
                }
            }
            if let Some(s) = v.get("travel_mode").and_then(|x| x.as_str()) {
                match parse_travel_mode(s) {
                    Some(m) => patch.travel_mode = Some(m),
                    None => return json_rpc_error(&id_json, -32602, &format!("Invalid travel_mode: {s}")),
                }
            }
            if let Some(b) = v.get("warp_enabled").and_then(|x| x.as_bool()) {
                patch.warp_enabled = Some(b);
            }
            if let Some(s) = v.get("cutscene_skip_mode").and_then(|x| x.as_str()) {
                match parse_cutscene_skip_mode(s) {
                    Some(m) => patch.cutscene_skip_mode = Some(m),
                    None => return json_rpc_error(&id_json, -32602, &format!("Invalid cutscene_skip_mode: {s}")),
                }
            }
            if let Some(b) = v.get("head_bounce").and_then(|x| x.as_bool()) {
                patch.head_bounce = Some(b);
            }
            if let Some(b) = v.get("nametags").and_then(|x| x.as_bool()) {
                patch.nametags = Some(b);
            }
            if let Some(s) = v.get("flight_mode").and_then(|x| x.as_str()) {
                match FlightMode::parse_str(s) {
                    Some(m) => patch.flight_mode = Some(m),
                    None => return json_rpc_error(&id_json, -32602, &format!("Invalid flight_mode: {s}")),
                }
            }
            if let Some(b) = v.get("allow_drop_in").and_then(|x| x.as_bool()) {
                patch.allow_drop_in = Some(b);
            }
            match ui::rpc_set_coop_config(patch) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "set_flight_mode" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(raw) = v
                .get("mode")
                .or_else(|| v.get("flight_mode"))
                .and_then(|x| x.as_str())
            else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'mode'");
            };
            let Some(mode) = FlightMode::parse_str(raw) else {
                return json_rpc_error(&id_json, -32602, &format!("Invalid flight_mode: {raw}"));
            };
            match ui::rpc_set_flight_mode(mode) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "toggle_flight" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let enable = v
                .get("enable")
                .or_else(|| v.get("enabled"))
                .and_then(|x| x.as_bool());
            match ui::rpc_toggle_flight(enable) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_host_lan" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let bind_addr = v.get("bind_addr").and_then(|x| x.as_str());
            let beacon_port = v.get("beacon_port").and_then(|x| x.as_u64()).map(|n| n as u16);
            let host_name = v.get("host_name").and_then(|x| x.as_str());
            let enable_beacon = v.get("enable_beacon").and_then(|x| x.as_bool());
            match ui::rpc_host_lan(bind_addr, beacon_port, host_name, enable_beacon) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_join_lan" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(host_addr) = v.get("host_addr").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'host_addr'");
            };
            let display_name = v.get("display_name").and_then(|x| x.as_str());
            match ui::rpc_join_lan(host_addr, display_name) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_host_steam" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let world_id = v.get("world_id").and_then(|x| x.as_str());
            match ui::rpc_host_steam(world_id) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_join_code" => {
            let Some(code) = extract_json_string_field(params, "code") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'code'");
            };
            match ui::rpc_join_code(&code) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_leave_session" => match ui::rpc_leave_session() {
            Ok(body) => json_rpc_ok(&id_json, &body),
            Err(e) => json_rpc_error(&id_json, -32000, &e),
        },
        "coop_kick_peer" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(pid) = v.get("peer_id").and_then(|x| x.as_u64()) else {
                return json_rpc_error(&id_json, -32602, "Missing integer param 'peer_id'");
            };
            let reason = v.get("reason").and_then(|x| x.as_str()).unwrap_or("Kicked");
            let ban = v.get("ban").and_then(|x| x.as_bool()).unwrap_or(false);
            match ui::rpc_kick_peer(pid as PeerId, reason, ban) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_set_peer_mod" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(pid) = v.get("peer_id").and_then(|x| x.as_u64()) else {
                return json_rpc_error(&id_json, -32602, "Missing integer param 'peer_id'");
            };
            let Some(enabled) = v.get("enabled").and_then(|x| x.as_bool()) else {
                return json_rpc_error(&id_json, -32602, "Missing boolean param 'enabled'");
            };
            match ui::rpc_set_peer_mod(pid as PeerId, enabled) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_sandbox_action" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let action = match parse_cheat_action(&v) {
                Ok(a) => a,
                Err(e) => return json_rpc_error(&id_json, -32602, &e),
            };
            let spoof_send = v
                .get("spoof_send")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let res = if spoof_send {
                ui::rpc_sandbox_action_raw_wire(action)
            } else {
                ui::rpc_sandbox_action(action)
            };
            match res {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_show_toast" => {
            let Some(msg) = extract_json_string_field(params, "message") else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'message'");
            };
            let kind = extract_json_string_field(params, "kind");
            match ui::rpc_show_toast(&msg, kind.as_deref()) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_set_nametags_preview" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let photo_mode = v.get("photo_mode").and_then(|x| x.as_bool());
            let mut entries = Vec::new();
            if let Some(arr) = v.get("entries").and_then(|x| x.as_array()) {
                for (idx, item) in arr.iter().enumerate() {
                    let peer_id = item
                        .get("peer_id")
                        .and_then(|x| x.as_u64())
                        .unwrap_or((idx + 2) as u64) as PeerId;
                    let display_name = item
                        .get("display_name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("Friend")
                        .to_string();
                    let zone = item
                        .get("zone")
                        .and_then(|x| x.as_str())
                        .unwrap_or("TutHome")
                        .to_string();
                    let is_host = item.get("is_host").and_then(|x| x.as_bool()).unwrap_or(false);
                    let world_pos = item
                        .get("world_pos")
                        .and_then(|x| x.as_array())
                        .filter(|a| a.len() == 3)
                        .map(|a| {
                            [
                                a[0].as_f64().unwrap_or(0.0) as f32,
                                a[1].as_f64().unwrap_or(0.0) as f32,
                                a[2].as_f64().unwrap_or(0.0) as f32,
                            ]
                        })
                        .unwrap_or([0.0, 0.0, 0.0]);
                    let screen_override = item
                        .get("screen_override")
                        .and_then(|x| x.as_array())
                        .filter(|a| a.len() == 2)
                        .map(|a| {
                            [
                                a[0].as_f64().unwrap_or(960.0) as f32,
                                a[1].as_f64().unwrap_or(420.0) as f32,
                            ]
                        });
                    entries.push(ui::hud_toasts::NametagEntry {
                        peer_id,
                        display_name,
                        zone,
                        world_pos,
                        is_host,
                        screen_override,
                        projected_screen: screen_override,
                        visible: screen_override.is_some(),
                    });
                }
            }
            match ui::rpc_set_nametags_preview(entries, photo_mode) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_set_preview_roster" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let roster = if v.get("roster").is_none() || v.get("roster").is_some_and(|x| x.is_null())
            {
                None
            } else {
                let mut list = Vec::new();
                if let Some(arr) = v.get("roster").and_then(|x| x.as_array()) {
                    for (idx, item) in arr.iter().enumerate() {
                        list.push(ui::registry::RosterPlayerView {
                            peer_id: item
                                .get("peer_id")
                                .and_then(|x| x.as_u64())
                                .unwrap_or((idx + 1) as u64) as PeerId,
                            steam_id: item
                                .get("steam_id")
                                .and_then(|x| x.as_u64())
                                .unwrap_or(76561198000000100 + idx as u64),
                            display_name: item
                                .get("display_name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("Player")
                                .to_string(),
                            is_host: item
                                .get("is_host")
                                .and_then(|x| x.as_bool())
                                .unwrap_or(idx == 0),
                            is_local: item
                                .get("is_local")
                                .and_then(|x| x.as_bool())
                                .unwrap_or(idx == 0),
                            is_mod: item.get("is_mod").and_then(|x| x.as_bool()).unwrap_or(false),
                            ping_ms: item
                                .get("ping_ms")
                                .and_then(|x| x.as_u64())
                                .map(|n| n as u32),
                            zone: item
                                .get("zone")
                                .and_then(|x| x.as_str())
                                .unwrap_or("TutHome")
                                .to_string(),
                            ready: item.get("ready").and_then(|x| x.as_bool()).unwrap_or(true),
                            avatar_rgba: None,
                        });
                    }
                }
                Some(list)
            };
            match ui::rpc_set_preview_roster(roster) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32000, &e),
            }
        }
        "coop_cutscene_vote" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(action) = v.get("action").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'action'");
            };
            let seq_name = v.get("seq_name").and_then(|x| x.as_str());
            let peer_id = v.get("peer_id").and_then(|x| x.as_u64()).map(|n| n as PeerId);
            let voted = v.get("voted").and_then(|x| x.as_bool());
            let eligible_peers = v
                .get("eligible_peers")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|n| n.as_u64().map(|p| p as PeerId))
                        .collect::<Vec<_>>()
                });
            let mode = match v.get("mode").and_then(|x| x.as_str()) {
                Some(s) => match parse_cutscene_skip_mode(s) {
                    Some(m) => Some(m),
                    None => return json_rpc_error(&id_json, -32602, &format!("Invalid mode: {s}")),
                },
                None => None,
            };
            let show_overlay = v.get("show_overlay").and_then(|x| x.as_bool());
            match ui::rpc_cutscene_vote_action(
                action,
                seq_name,
                peer_id,
                voted,
                eligible_peers,
                mode,
                show_overlay,
            ) {
                Ok(body) => json_rpc_ok(&id_json, &body),
                Err(e) => json_rpc_error(&id_json, -32602, &e),
            }
        }
        "get_gameplay_sync_status" => json_rpc_ok(&id_json, &sync::snapshot_gameplay_sync_json()),
        "coop_enter_world" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let location = v
                .get("location")
                .or_else(|| v.get("location_id"))
                .and_then(|x| x.as_str())
                .map(str::to_string);
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::EnterWorld { location })
        }
        "coop_travel_to" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(location_id) = v
                .get("location_id")
                .or_else(|| v.get("location"))
                .and_then(|x| x.as_str())
            else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'location_id'");
            };
            let force_follow_warp = v
                .get("force_follow_warp")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::TravelTo {
                    location_id: location_id.to_string(),
                    force_follow_warp,
                },
            )
        }
        "coop_warp_to_peer" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let target_peer_id = v
                .get("peer_id")
                .and_then(|x| x.as_u64())
                .map(|n| n as PeerId)
                .unwrap_or(HOST_PEER_ID);
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::WarpToPeer { target_peer_id })
        }
        "coop_set_tut_barn_stage" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(raw) = v.get("stage").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'stage'");
            };
            let Some(stage) = parse_tut_barn_stage(raw) else {
                return json_rpc_error(&id_json, -32602, &format!("Invalid stage: {raw}"));
            };
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::SetTutBarnStage { stage })
        }
        "coop_set_garage_door" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(z_cm) = v.get("z_cm").and_then(|x| x.as_f64()) else {
                return json_rpc_error(&id_json, -32602, "Missing number param 'z_cm'");
            };
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::SetGarageDoor { z_cm: z_cm as f32 })
        }
        "coop_drive_local_pawn" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let delta_pos = parse_f32_3(v.get("delta_pos"));
            let abs_pos = parse_f32_3(v.get("abs_pos"));
            let yaw_deg = v.get("yaw_deg").and_then(|x| x.as_f64()).map(|n| n as f32);
            let vel = parse_f32_3(v.get("vel"));
            let montage = match v.get("montage").and_then(|x| x.as_str()) {
                Some(s) => match parse_anim_montage(s) {
                    Some(m) => Some(m),
                    None => return json_rpc_error(&id_json, -32602, &format!("Invalid montage: {s}")),
                },
                None => None,
            };
            let held_item = match v.get("held_item") {
                Some(hi) if hi.is_object() => {
                    let kind_s = hi.get("kind").and_then(|x| x.as_str()).unwrap_or("empty");
                    let Some(kind) = parse_held_item_kind(kind_s) else {
                        return json_rpc_error(&id_json, -32602, &format!("Invalid held_item.kind: {kind_s}"));
                    };
                    let mesh = hi
                        .get("mesh_path")
                        .and_then(|x| x.as_str())
                        .map(str::to_string);
                    Some((kind, mesh))
                }
                _ => None,
            };
            let trigger_bounce = v
                .get("trigger_bounce")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let trigger_head_bounce = v
                .get("trigger_head_bounce")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::DriveLocalPawn {
                    delta_pos,
                    abs_pos,
                    yaw_deg,
                    vel,
                    montage,
                    held_item,
                    trigger_bounce,
                    trigger_head_bounce,
                },
            )
        }
        "coop_set_outfit" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(section) = v.get("section").and_then(|x| x.as_u64()) else {
                return json_rpc_error(&id_json, -32602, "Missing integer param 'section' (0|1|2)");
            };
            let slot = v
                .get("asset_path")
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|path| OutfitSlot {
                    asset_path: path.to_string(),
                    colors: parse_colors_3x3(v.get("colors")).unwrap_or([[1.0, 1.0, 1.0]; 3]),
                });
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::SetOutfit {
                    section: section as u8,
                    slot,
                },
            )
        }
        "coop_place_decoration" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let record = match parse_decoration_record(&v) {
                Ok(r) => r,
                Err(msg) => return json_rpc_error(&id_json, -32602, &msg),
            };
            let is_throw = v.get("is_throw").and_then(|x| x.as_bool()).unwrap_or(false);
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::PlaceDecoration { record, is_throw },
            )
        }
        "coop_adjust_decoration" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(guid) = v.get("guid").and_then(|x| x.as_str()).and_then(Guid::from_hex) else {
                return json_rpc_error(&id_json, -32602, "Missing valid 32-hex param 'guid'");
            };
            let Some(kind) = parse_user_adjustment_type(v.get("kind")) else {
                return json_rpc_error(&id_json, -32602, "Missing or invalid param 'kind'");
            };
            let data = AdjustmentRawData {
                float_val: v.get("float_val").and_then(|x| x.as_f64()).unwrap_or(0.0),
                bool_val: v.get("bool_val").and_then(|x| x.as_bool()).unwrap_or(false),
                int_val: v.get("int_val").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                string_val: v
                    .get("string_val")
                    .and_then(|x| x.as_str())
                    .unwrap_or_default()
                    .to_string(),
                vector_val: parse_f64_3(v.get("vector_val")).unwrap_or([0.0; 3]),
                validated: v.get("validated").and_then(|x| x.as_bool()).unwrap_or(true),
            };
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::AdjustDecoration { guid, kind, data },
            )
        }
        "coop_swap_decoration" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(guid) = v.get("guid").and_then(|x| x.as_str()).and_then(Guid::from_hex) else {
                return json_rpc_error(&id_json, -32602, "Missing valid 32-hex param 'guid'");
            };
            let Some(new_style) = v.get("new_style").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'new_style'");
            };
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::SwapDecoration {
                    guid,
                    new_style: new_style.to_string(),
                },
            )
        }
        "coop_remove_decoration" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(guid) = v.get("guid").and_then(|x| x.as_str()).and_then(Guid::from_hex) else {
                return json_rpc_error(&id_json, -32602, "Missing valid 32-hex param 'guid'");
            };
            let cascade = v.get("cascade").and_then(|x| x.as_bool()).unwrap_or(true);
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::RemoveDecoration { guid, cascade })
        }
        "coop_test_undo_guard" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(guid) = v.get("guid").and_then(|x| x.as_str()).and_then(Guid::from_hex) else {
                return json_rpc_error(&id_json, -32602, "Missing valid 32-hex param 'guid'");
            };
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::TestUndoGuard { guid })
        }
        "coop_force_resync_zone" => dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::ForceResyncZone),
        "coop_collect_coin" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(coin_guid) = v
                .get("coin_guid")
                .or_else(|| v.get("guid"))
                .and_then(|x| x.as_str())
                .and_then(Guid::from_hex)
            else {
                return json_rpc_error(&id_json, -32602, "Missing valid 32-hex param 'coin_guid'");
            };
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::CollectCoin { coin_guid })
        }
        "coop_request_purchase" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(item_asset_path) = v.get("item_asset_path").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'item_asset_path'");
            };
            let kind_s = v.get("kind").and_then(|x| x.as_str()).unwrap_or("decoration");
            let kind = match kind_s.to_ascii_lowercase().as_str() {
                "decoration" | "dec" => PurchaseKind::Decoration,
                "clothing" | "outfit" => PurchaseKind::Clothing,
                _ => return json_rpc_error(&id_json, -32602, &format!("Invalid purchase kind: {kind_s}")),
            };
            let cost = v.get("cost").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::RequestPurchase {
                    item_asset_path: item_asset_path.to_string(),
                    kind,
                    cost,
                },
            )
        }
        "coop_set_cheer" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let fraction = v.get("fraction").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
            let visible = v.get("visible").and_then(|x| x.as_bool()).unwrap_or(true);
            let complete_unlock = v
                .get("complete_unlock")
                .and_then(|x| x.as_str())
                .map(str::to_string);
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::SetCheer {
                    fraction,
                    visible,
                    complete_unlock,
                },
            )
        }
        "coop_sync_flag" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let flag = v.get("flag").and_then(|x| x.as_str()).map(str::to_string);
            let unlock_loc = v
                .get("unlock_loc")
                .or_else(|| v.get("unlocked_location"))
                .and_then(|x| x.as_str())
                .map(str::to_string);
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::SyncFlag { flag, unlock_loc })
        }
        "coop_relay_npc_voice" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let npc_class = v
                .get("npc_class")
                .and_then(|x| x.as_str())
                .unwrap_or("Character_Chuck_C")
                .to_string();
            let Some(line_id) = v.get("line_id").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'line_id'");
            };
            let npc_pos = parse_f32_3(v.get("npc_pos")).unwrap_or([0.0; 3]);
            let speaker_is_bean = v
                .get("speaker_is_bean")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::RelayNpcVoice {
                    npc_class,
                    line_id: line_id.to_string(),
                    npc_pos,
                    speaker_is_bean,
                },
            )
        }
        "coop_trigger_cutscene" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(seq_name) = v.get("seq_name").and_then(|x| x.as_str()) else {
                return json_rpc_error(&id_json, -32602, "Missing string param 'seq_name'");
            };
            let skippable = v.get("skippable").and_then(|x| x.as_bool()).unwrap_or(true);
            let is_bink = v.get("is_bink").and_then(|x| x.as_bool()).unwrap_or(false);
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::TriggerCutscene {
                    seq_name: seq_name.to_string(),
                    skippable,
                    is_bink,
                },
            )
        }
        "coop_end_cutscene" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let seq_name = v
                .get("seq_name")
                .and_then(|x| x.as_str())
                .map(str::to_string);
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::EndCutscene { seq_name })
        }
        "coop_sync_cutscene_clock" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let seq_name = v
                .get("seq_name")
                .and_then(|x| x.as_str())
                .map(str::to_string);
            let Some(time_sec) = v.get("time_sec").and_then(|x| x.as_f64()) else {
                return json_rpc_error(&id_json, -32602, "Missing number param 'time_sec'");
            };
            dispatch_gp_rpc(
                &id_json,
                sync::GameplayRpcOp::SyncCutsceneClock {
                    seq_name,
                    time_sec: time_sec as f32,
                },
            )
        }
        "coop_set_game_paused" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let Some(paused) = v.get("paused").and_then(|x| x.as_bool()) else {
                return json_rpc_error(&id_json, -32602, "Missing boolean param 'paused'");
            };
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::SetGamePaused { paused })
        }
        "coop_inspect_ue" => {
            let v: serde_json::Value = serde_json::from_str(params).unwrap_or_default();
            let target = v
                .get("target")
                .and_then(|x| x.as_str())
                .unwrap_or("live_diag")
                .to_string();
            dispatch_gp_rpc(&id_json, sync::GameplayRpcOp::InspectUe { target })
        }
        other => json_rpc_error(&id_json, -32601, &format!("Method not found: {other}")),
    }
}

fn dispatch_gp_rpc(id_json: &str, op: sync::GameplayRpcOp) -> String {
    match ui::rpc_execute_gameplay(op) {
        Ok(body) => json_rpc_ok(id_json, &body),
        Err(e) => json_rpc_error(id_json, -32000, &e),
    }
}

fn parse_tut_barn_stage(raw: &str) -> Option<TutBarnStageKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "confirmed" => Some(TutBarnStageKind::Confirmed),
        "leaving" => Some(TutBarnStageKind::Leaving),
        "walk" => Some(TutBarnStageKind::Walk),
        _ => None,
    }
}

fn parse_anim_montage(raw: &str) -> Option<AnimMontageId> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "jump" => Some(AnimMontageId::Jump),
        "fallstart" | "fall_start" => Some(AnimMontageId::FallStart),
        "throw01" | "throw" => Some(AnimMontageId::Throw01),
        "throwvar2" | "throw_var2" => Some(AnimMontageId::ThrowVar2),
        "throwvar3" | "throw_var3" => Some(AnimMontageId::ThrowVar3),
        "reload" => Some(AnimMontageId::Reload),
        "grabfrombag" | "grab_from_bag" => Some(AnimMontageId::GrabFromBag),
        "bumpfwd" | "bump_fwd" => Some(AnimMontageId::BumpFwd),
        "runchangedir180" | "run_change_dir_180" => Some(AnimMontageId::RunChangeDir180),
        "runstop" | "run_stop" => Some(AnimMontageId::RunStop),
        _ => None,
    }
}

fn parse_held_item_kind(raw: &str) -> Option<HeldItemKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "empty" | "none" => Some(HeldItemKind::Empty),
        "scissors" => Some(HeldItemKind::Scissors),
        "stringlight" | "string_light" => Some(HeldItemKind::StringLight),
        "neon" => Some(HeldItemKind::Neon),
        "prop" => Some(HeldItemKind::Prop),
        "ornament" => Some(HeldItemKind::Ornament),
        "garland" => Some(HeldItemKind::Garland),
        "tinsel" => Some(HeldItemKind::Tinsel),
        _ => None,
    }
}

fn parse_user_adjustment_type(v: Option<&serde_json::Value>) -> Option<UserAdjustmentType> {
    let val = v?;
    if let Some(n) = val.as_u64() {
        return UserAdjustmentType::from_ue_byte(n as u8);
    }
    let s = val.as_str()?.trim().to_ascii_lowercase();
    match s.as_str() {
        "tension" | "0" => Some(UserAdjustmentType::Tension),
        "size" | "1" => Some(UserAdjustmentType::Size),
        "rotation" | "2" => Some(UserAdjustmentType::Rotation),
        "spacing" | "5" => Some(UserAdjustmentType::Spacing),
        "hangingmeshorientation" | "hanging_mesh_orientation" | "orientation" | "6" => {
            Some(UserAdjustmentType::HangingMeshOrientation)
        }
        other => UserAdjustmentType::from_ue_enum_name(other),
    }
}

fn parse_f32_3(v: Option<&serde_json::Value>) -> Option<[f32; 3]> {
    let a = v?.as_array()?;
    if a.len() != 3 {
        return None;
    }
    Some([
        a[0].as_f64()? as f32,
        a[1].as_f64()? as f32,
        a[2].as_f64()? as f32,
    ])
}

fn parse_f64_3(v: Option<&serde_json::Value>) -> Option<[f64; 3]> {
    let a = v?.as_array()?;
    if a.len() != 3 {
        return None;
    }
    Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?])
}

fn parse_f64_4(v: Option<&serde_json::Value>) -> Option<[f64; 4]> {
    let a = v?.as_array()?;
    if a.len() != 4 {
        return None;
    }
    Some([a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?, a[3].as_f64()?])
}

fn parse_colors_3x3(v: Option<&serde_json::Value>) -> Option<[[f32; 3]; 3]> {
    let arr = v?.as_array()?;
    if arr.len() < 3 {
        return None;
    }
    Some([
        parse_f32_3(arr.first())?,
        parse_f32_3(arr.get(1))?,
        parse_f32_3(arr.get(2))?,
    ])
}

fn parse_decoration_record(v: &serde_json::Value) -> Result<DecorationRecord, String> {
    let style_path = v
        .get("style_path")
        .and_then(|x| x.as_str())
        .ok_or_else(|| "Missing string param 'style_path'".to_string())?
        .to_string();
    let guid = match v.get("guid").and_then(|x| x.as_str()) {
        Some(hex) => Guid::from_hex(hex).ok_or_else(|| format!("Invalid hex guid: {hex}"))?,
        None => {
            let now = sync::catalog::now_unix_ms() as u128;
            let bytes = now.to_le_bytes();
            let mut out = [0u8; 16];
            out.copy_from_slice(&bytes);
            if out == [0u8; 16] {
                out[0] = 1;
            }
            Guid(out)
        }
    };
    let parent_guid = v
        .get("parent_guid")
        .and_then(|x| x.as_str())
        .and_then(Guid::from_hex)
        .unwrap_or(Guid::ZERO);
    let class_path = v
        .get("class_path")
        .and_then(|x| x.as_str())
        .unwrap_or("/Game/Blueprints/Cables/BP_Decoration_Cable.BP_Decoration_Cable_C")
        .to_string();
    let particle_positions = v
        .get("particle_positions")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|pt| parse_f64_3(Some(pt)))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(DecorationRecord {
        guid,
        class_path,
        start_rotation_quat: parse_f64_4(v.get("start_rotation_quat")).unwrap_or([0.0, 0.0, 0.0, 1.0]),
        start_translation: parse_f64_3(v.get("start_translation")).unwrap_or([0.0; 3]),
        start_scale: parse_f64_3(v.get("start_scale")).unwrap_or([1.0, 1.0, 1.0]),
        end_location: parse_f64_3(v.get("end_location")).unwrap_or([100.0, 0.0, 0.0]),
        length: v.get("length").and_then(|x| x.as_f64()).unwrap_or(100.0),
        parent_guid,
        style_path,
        adjustments: std::collections::BTreeMap::new(),
        particle_positions,
        rendered_mesh_scale: parse_f32_3(v.get("rendered_mesh_scale")).unwrap_or([1.0, 1.0, 1.0]),
        icicle_variant: v.get("icicle_variant").and_then(|x| x.as_u64()).map(|n| n as u8),
    })
}

fn json_rpc_ok(id_json: &str, result_json: &str) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{result_json}}}")
}

fn json_rpc_error(id_json: &str, code: i32, message: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":{code},\"message\":{}}}}}",
        json_str(message)
    )
}

pub fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_str(v: Option<&str>) -> String {
    match v {
        Some(s) => json_str(s),
        None => "null".to_string(),
    }
}

fn json_opt_bool(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "true",
        Some(false) => "false",
        None => "null",
    }
}

fn serialize_status_json(s: &StatusView) -> String {
    let misses_json: Vec<String> = s.aob_misses.iter().map(|m| json_str(m)).collect();
    let fps_str = if s.fps_est.is_finite() {
        format!("{:.2}", s.fps_est)
    } else {
        "0.00".to_string()
    };
    let dt_str = if s.last_delta_seconds.is_finite() {
        format!("{:.6}", s.last_delta_seconds)
    } else {
        "0.000000".to_string()
    };
    format!(
        concat!(
            "{{",
            "\"pid\":{},",
            "\"exe\":{},",
            "\"version\":{},",
            "\"uptime_ms\":{},",
            "\"bg_playtest\":{},",
            "\"test_save_root\":{},",
            "\"log_path\":{},",
            "\"winhttp_prewarmed\":{},",
            "\"winhttp_total\":{},",
            "\"boot_stage\":{},",
            "\"boot_error\":{},",
            "\"steam_loaded\":{},",
            "\"hooks_installed\":{},",
            "\"aob\":{{",
            "\"total\":{},\"hits\":{},\"misses_count\":{},\"misses\":[{}],",
            "\"exact_rva_matches\":{},\"process_event_vtable_match\":{}",
            "}},",
            "\"engine\":{{",
            "\"ready\":{},\"name_pool_init\":{},\"num_uobjects\":{},",
            "\"gworld_ptr\":\"0x{:x}\",\"gengine_ptr\":\"0x{:x}\",",
            "\"process_event_calls\":{},\"tick_calls\":{},",
            "\"last_delta_seconds\":{},\"fps_est\":{},",
            "\"tick_ms_p50\":{:.3},\"tick_ms_p95\":{:.3},\"tick_ms_p99\":{:.3},\"tick_ms_max\":{:.3},",
            "\"callback_panic_count\":{}",
            "}}",
            "}}"
        ),
        s.pid,
        json_str(&s.exe),
        json_str(&s.version),
        s.uptime_ms,
        s.bg_playtest,
        json_opt_str(s.test_save_root.as_deref()),
        json_opt_str(s.log_path.as_deref()),
        s.winhttp_prewarmed,
        s.winhttp_total,
        json_str(&s.boot_stage),
        json_opt_str(s.boot_error.as_deref()),
        s.steam_loaded,
        s.hooks_installed,
        s.aob_total,
        s.aob_hits,
        s.aob_misses.len(),
        misses_json.join(","),
        s.aob_exact_rva_matches,
        json_opt_bool(s.process_event_vtable_match),
        s.engine_ready,
        s.name_pool_init,
        s.num_uobjects,
        s.gworld_ptr,
        s.gengine_ptr,
        s.process_event_calls,
        s.tick_calls,
        dt_str,
        fps_str,
        s.tick_ms_p50,
        s.tick_ms_p95,
        s.tick_ms_p99,
        s.tick_ms_max,
        s.callback_panic_count
    )
}

fn serialize_perf_telemetry_json(reset_after: bool) -> String {
    let perf = boot::snapshot_tick_perf(reset_after);
    let gp = sync::snapshot_gameplay_sync();
    let dec = gp.decorations;
    serde_json::json!({
        "sample_count": perf.sample_count,
        "ring_len": perf.ring_len,
        "window_secs": perf.window_secs,
        "avg_fps": perf.avg_fps,
        "wall_fps": perf.wall_fps,
        "tick_ms_avg": perf.tick_ms_avg,
        "tick_ms_min": perf.tick_ms_min,
        "tick_ms_p50": perf.tick_ms_p50,
        "tick_ms_p95": perf.tick_ms_p95,
        "tick_ms_p99": perf.tick_ms_p99,
        "tick_ms_max": perf.tick_ms_max,
        "tick_ms": {
            "avg": perf.tick_ms_avg,
            "min": perf.tick_ms_min,
            "p50": perf.tick_ms_p50,
            "p95": perf.tick_ms_p95,
            "p99": perf.tick_ms_p99,
            "max": perf.tick_ms_max
        },
        "mod_tick_ms": {
            "avg": perf.mod_tick_ms_avg,
            "p50": perf.mod_tick_ms_p50,
            "p95": perf.mod_tick_ms_p95,
            "p99": perf.mod_tick_ms_p99,
            "max": perf.mod_tick_ms_max
        },
        "hitches": {
            "over_16_7ms": perf.hitches_over_16_7ms,
            "over_33_3ms": perf.hitches_over_33_3ms,
            "over_50ms": perf.hitches_over_50ms,
            "over_100ms": perf.hitches_over_100ms
        },
        "working_set_bytes": perf.working_set_bytes,
        "working_set_mb": perf.working_set_mb,
        "tick_calls": perf.tick_calls,
        "cb_ticks": perf.cb_ticks,
        "callback_panic_count": lutt_ue5::hooks::callback_panic_count()
            .saturating_add(lutt_transport::steam_callbacks::callback_panic_count()),
        "decorations": {
            "active_zone_count": dec.active_zone_count,
            "pending_ue_spawns": dec.pending_ue_spawns,
            "pending_ue_ops": dec.pending_ue_ops,
            "ue_spawns_paced_total": dec.ue_spawns_paced_total,
            "actor_scans_total": dec.actor_scans_total
        }
    })
    .to_string()
}

fn serialize_aob_details_json(s: &StatusView) -> String {
    let items: Vec<String> = s
        .aob_entries
        .iter()
        .map(|e| {
            format!(
                "{{\"name\":{},\"matched_aob\":{},\"expected_rva\":\"0x{:x}\",\"resolved_rva\":\"0x{:x}\",\"va\":\"0x{:x}\",\"exact_rva_match\":{}}}",
                json_str(&e.name),
                e.matched_aob,
                e.expected_rva,
                e.resolved_rva,
                e.va,
                e.exact_rva_match
            )
        })
        .collect();
    format!("{{\"total\":{},\"hits\":{},\"entries\":[{}]}}", s.aob_total, s.aob_hits, items.join(","))
}

fn parse_prompt_platform(raw: &str) -> Option<PromptPlatform> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(PromptPlatform::Auto),
        "kbm" | "kb+m" | "keyboard" => Some(PromptPlatform::Kbm),
        "xbox" => Some(PromptPlatform::Xbox),
        "playstation" | "ps" | "ps5" => Some(PromptPlatform::PlayStation),
        "nintendo" | "switch" => Some(PromptPlatform::Nintendo),
        _ => None,
    }
}

fn parse_hold_toggle(raw: &str) -> Option<HoldToggleMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "hold" => Some(HoldToggleMode::Hold),
        "toggle" => Some(HoldToggleMode::Toggle),
        _ => None,
    }
}

fn parse_lobby_privacy(raw: &str) -> Option<LobbyPrivacy> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "private" => Some(LobbyPrivacy::Private),
        "friends" | "friendsonly" | "friends_only" => Some(LobbyPrivacy::FriendsOnly),
        "public" => Some(LobbyPrivacy::Public),
        _ => None,
    }
}

fn parse_travel_mode(raw: &str) -> Option<TravelMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "freeroam" | "free_roam" | "free" => Some(TravelMode::FreeRoam),
        "followhost" | "follow_host" | "follow" => Some(TravelMode::FollowHost),
        _ => None,
    }
}

fn parse_cutscene_skip_mode(raw: &str) -> Option<CutsceneSkipMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "unanimous" => Some(CutsceneSkipMode::Unanimous),
        "majority" => Some(CutsceneSkipMode::Majority),
        "host" | "hostonly" | "host_only" => Some(CutsceneSkipMode::HostOnly),
        "any" | "anyone" | "any_player" => Some(CutsceneSkipMode::Anyone),
        _ => None,
    }
}

fn parse_imc_context(raw: &str) -> Option<ImcContext> {
    match raw.trim() {
        "IMC_HolidayDefault" | "HolidayDefault" => Some(ImcContext::HolidayDefault),
        "IMC_PhotoMode" | "PhotoMode" => Some(ImcContext::PhotoMode),
        "IMC_UserInterface" | "UserInterface" => Some(ImcContext::UserInterface),
        "IMC_DecorationUserAdjustment" | "DecorationUserAdjustment" => {
            Some(ImcContext::DecorationUserAdjustment)
        }
        _ => None,
    }
}

fn parse_device_slot(raw: &str) -> Option<DeviceSlot> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "kbm" | "keyboard" | "mouse" => Some(DeviceSlot::Kbm),
        "gamepad" | "controller" | "pad" => Some(DeviceSlot::Gamepad),
        _ => None,
    }
}

fn parse_action_slot(params: &str) -> Result<ActionSlot, String> {
    let imc_s = extract_json_string_field(params, "imc")
        .ok_or_else(|| "Missing string param 'imc'".to_string())?;
    let imc = parse_imc_context(&imc_s).ok_or_else(|| format!("Invalid imc: {imc_s}"))?;
    let action = extract_json_string_field(params, "action")
        .ok_or_else(|| "Missing string param 'action'".to_string())?;
    let slot_id = extract_json_string_field(params, "slot_id")
        .ok_or_else(|| "Missing string param 'slot_id'".to_string())?;
    let dev_s = extract_json_string_field(params, "device")
        .ok_or_else(|| "Missing string param 'device'".to_string())?;
    let device = parse_device_slot(&dev_s).ok_or_else(|| format!("Invalid device: {dev_s}"))?;
    Ok(ActionSlot { imc, action, slot_id, device })
}

fn serialize_action_slot_json(slot: &ActionSlot) -> String {
    let dev = match slot.device {
        DeviceSlot::Kbm => "Kbm",
        DeviceSlot::Gamepad => "Gamepad",
    };
    format!(
        "{{\"imc\":{},\"action\":{},\"slot_id\":{},\"device\":{}}}",
        json_str(slot.imc.asset_name()),
        json_str(&slot.action),
        json_str(&slot.slot_id),
        json_str(dev)
    )
}

fn serialize_bind_check_json(check: &BindCheck) -> String {
    match check {
        BindCheck::Clean => "{\"kind\":\"Clean\",\"slots\":[]}".to_string(),
        BindCheck::AntiSoftlockBlocked => "{\"kind\":\"AntiSoftlockBlocked\",\"slots\":[]}".to_string(),
        BindCheck::SoftSharedPair(slots) => {
            let items: Vec<String> = slots.iter().map(serialize_action_slot_json).collect();
            format!("{{\"kind\":\"SoftSharedPair\",\"slots\":[{}]}}", items.join(","))
        }
        BindCheck::Conflict(slots) => {
            let items: Vec<String> = slots.iter().map(serialize_action_slot_json).collect();
            format!("{{\"kind\":\"Conflict\",\"slots\":[{}]}}", items.join(","))
        }
    }
}

/// Extract the `"params": { ... }` JSON object slice if present, else fall back to `json`.
fn extract_params_slice(json: &str) -> &str {
    let Some(val) = locate_json_field_value(json, "params") else {
        return json;
    };
    if !val.starts_with('{') {
        return json;
    }
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in val.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return &val[..=idx];
                }
            }
            _ => {}
        }
    }
    json
}

/// Locate the trimmed value substring immediately after `"key" :` inside a JSON object.
fn locate_json_field_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut search_from = 0usize;
    while let Some(rel) = json[search_from..].find(&needle) {
        let abs = search_from + rel;
        let after = json[abs + needle.len()..].trim_start();
        if let Some(rest) = after.strip_prefix(':') {
            return Some(rest.trim_start());
        }
        search_from = abs + needle.len();
    }
    None
}

/// Extract a string value for `"key": "value"` from a JSON object.
fn extract_json_string_field(json: &str, key: &str) -> Option<String> {
    let val_str = locate_json_field_value(json, key)?;
    let after_q = val_str.strip_prefix('"')?;
    parse_json_quoted_string(after_q)
}

/// Extract an optional string value (`"key": "value"` -> `Some(Some(v))`, `"key": null` -> `Some(None)`).
fn extract_json_opt_string_field(json: &str, key: &str) -> Option<Option<String>> {
    let val_str = locate_json_field_value(json, key)?;
    if val_str.starts_with("null") {
        return Some(None);
    }
    let after_q = val_str.strip_prefix('"')?;
    Some(Some(parse_json_quoted_string(after_q)?))
}

fn extract_json_bool_field(json: &str, key: &str) -> Option<bool> {
    let val_str = locate_json_field_value(json, key)?;
    if val_str.starts_with("true") {
        Some(true)
    } else if val_str.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn extract_json_f32_field(json: &str, key: &str) -> Option<f32> {
    let val_str = locate_json_field_value(json, key)?;
    let token: String = val_str
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(*c, '-' | '+' | '.' | 'e' | 'E'))
        .collect();
    if token.is_empty() {
        return None;
    }
    token.parse::<f32>().ok()
}

fn parse_hex4(chars: &mut std::str::Chars<'_>) -> Option<u16> {
    let mut val = 0u16;
    for _ in 0..4 {
        let digit = chars.next()?.to_digit(16)? as u16;
        val = (val << 4) | digit;
    }
    Some(val)
}

fn parse_json_quoted_string(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000C}'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let unit = parse_hex4(&mut chars)?;
                    if (0xD800..=0xDBFF).contains(&unit) {
                        // RFC 8259 UTF-16 surrogate pair (`\uD800..\uDBFF\uDC00..\uDFFF`).
                        let mut lookahead = chars.clone();
                        if lookahead.next() == Some('\\') && lookahead.next() == Some('u') {
                            if let Some(low) = parse_hex4(&mut lookahead) {
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    chars = lookahead;
                                    let cp = 0x10000
                                        + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    out.push(
                                        char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER),
                                    );
                                    continue;
                                }
                            }
                        }
                        out.push(char::REPLACEMENT_CHARACTER);
                    } else if (0xDC00..=0xDFFF).contains(&unit) {
                        out.push(char::REPLACEMENT_CHARACTER);
                    } else {
                        out.push(char::from_u32(unit as u32).unwrap_or(char::REPLACEMENT_CHARACTER));
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

/// Extract raw JSON token for `"id"` (string, integer, or null).
fn extract_json_id(json: &str) -> Option<String> {
    let key_pos = json.find("\"id\"")?;
    let rest = &json[key_pos + 4..];
    let colon_pos = rest.find(':')?;
    let val = rest[colon_pos + 1..].trim_start();
    if let Some(after_q) = val.strip_prefix('"') {
        let parsed = parse_json_quoted_string(after_q)?;
        return Some(json_str(&parsed));
    }
    if val.starts_with("null") {
        return Some("null".to_string());
    }
    let token: String = val
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    if !token.is_empty() && token != "-" {
        return Some(token);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_ping_and_get_status_and_errors() {
        let mut status = StatusView::default();
        status.pid = 4242;
        status.uptime_ms = 1234;
        status.bg_playtest = true;
        status.boot_stage = "ready".into();
        status.hooks_installed = true;
        status.aob_total = 30;
        status.aob_hits = 30;

        let pong = dispatch_json_rpc_line(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#, &status);
        assert!(pong.contains(r#""id":7"#));
        assert!(pong.contains(r#""pong":true"#));
        assert!(pong.contains(r#""pid":4242"#));

        let st = dispatch_json_rpc_line(r#"{"jsonrpc":"2.0","id":"req-1","method":"get_status"}"#, &status);
        assert!(st.contains(r#""id":"req-1""#));
        assert!(st.contains(r#""boot_stage":"ready""#));
        assert!(st.contains(r#""hooks_installed":true"#));

        let unk = dispatch_json_rpc_line(r#"{"jsonrpc":"2.0","id":9,"method":"no_such"}"#, &status);
        assert!(unk.contains("-32601"));

        let bad = dispatch_json_rpc_line("not json", &status);
        assert!(bad.contains("-32700"));
    }

    #[test]
    fn localhost_tcp_roundtrip() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let addr = spawn_server(port, &STOP).unwrap();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n").unwrap();
        stream.flush().unwrap();

        let mut line = String::new();
        let mut reader = BufReader::new(stream);
        reader.read_line(&mut line).unwrap();
        STOP.store(true, Ordering::Relaxed);
        assert!(line.contains(r#""pong":true"#), "unexpected reply: {line}");
    }

    #[test]
    fn phase2_rpc_ui_preview_and_param_parsing() {
        let _guard = remap_ui::UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let status = StatusView::default();
        let open = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":11,"method":"open_remapper_modal"}"#,
            &status,
        );
        assert!(open.contains(r#""ok":true"#), "open={open}");
        assert!(open.contains(r#""modal_open":true"#), "open={open}");

        let preview = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":12,"method":"set_ui_preview_state","params":{"diagram":"ps5","category":"Decorating","hover_key":"Gamepad_RightTrigger","mode":"listening"}}"#,
            &status,
        );
        assert!(preview.contains(r#""active_diagram":"ps5_dualsense""#), "preview={preview}");
        assert!(preview.contains(r#""highlight_mode":"listening""#), "preview={preview}");

        let chk = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":13,"method":"check_bind","params":{"imc":"IMC_HolidayDefault","action":"IA_Jump_H","slot_id":"kbm","device":"Kbm","new_key":"E"}}"#,
            &status,
        );
        assert!(chk.contains(r#""kind":"Conflict""#), "chk={chk}");

        let close = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":14,"method":"close_remapper_modal"}"#,
            &status,
        );
        assert!(close.contains(r#""modal_open":false"#), "close={close}");
    }

    #[test]
    fn phase3_rpc_coop_ui_save_and_cutscene_vote_roundtrip() {
        let _guard = ui::COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let status = StatusView::default();

        let main_open = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":20,"method":"open_main_coop_modal","params":{"view":"join_browse"}}"#,
            &status,
        );
        assert!(main_open.contains(r#""active_view":"join_browse""#), "main_open={main_open}");

        let cfg_set = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":21,"method":"set_coop_config","params":{"max_players":8,"lobby_privacy":"public","travel_mode":"follow_host","cutscene_skip_mode":"majority","head_bounce":true,"nametags":true}}"#,
            &status,
        );
        assert!(cfg_set.contains(r#""max_players":8"#), "cfg_set={cfg_set}");

        let roster = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":22,"method":"coop_set_preview_roster","params":{"roster":[{"peer_id":1,"display_name":"HostBean","is_host":true,"is_local":true,"ping_ms":0,"zone":"Downtown"},{"peer_id":2,"display_name":"CozyFriend","is_host":false,"is_local":false,"ping_ms":28,"zone":"Downtown"}]}}"#,
            &status,
        );
        assert!(roster.contains(r#""roster_count":2"#), "roster={roster}");

        let pause_open = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":23,"method":"open_pause_coop_modal","params":{"tab":"players"}}"#,
            &status,
        );
        assert!(pause_open.contains(r#""active_tab":"players""#), "pause_open={pause_open}");

        let vote_start = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":24,"method":"coop_cutscene_vote","params":{"action":"start","seq_name":"LS_StoryIntro","eligible_peers":[1,2,3],"show_overlay":true}}"#,
            &status,
        );
        assert!(vote_start.contains(r#""active":true"#), "vote_start={vote_start}");

        let vote_cast = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":25,"method":"coop_cutscene_vote","params":{"action":"vote","peer_id":1,"voted":true}}"#,
            &status,
        );
        assert!(vote_cast.contains(r#""votes_cast":1"#), "vote_cast={vote_cast}");

        let iso = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":26,"method":"get_save_isolation_status"}"#,
            &status,
        );
        assert!(iso.contains(r#""coop_save_active""#), "iso={iso}");

        let _ = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":27,"method":"coop_cutscene_vote","params":{"action":"end"}}"#,
            &status,
        );
        let _ = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":28,"method":"coop_set_preview_roster","params":{"roster":null}}"#,
            &status,
        );
        let _ = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":29,"method":"close_pause_coop_modal"}"#,
            &status,
        );
        let _ = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":30,"method":"close_main_coop_modal"}"#,
            &status,
        );
    }

    #[test]
    fn phase4_rpc_gameplay_sync_roundtrip() {
        let _guard = ui::COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let status = StatusView::default();

        let enter = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":40,"method":"coop_enter_world","params":{"location":"TutHome"}}"#,
            &status,
        );
        assert!(enter.contains(r#""location_id":"TutHome""#), "enter={enter}");

        let travel = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":41,"method":"coop_travel_to","params":{"location_id":"Suburb01"}}"#,
            &status,
        );
        assert!(travel.contains(r#""location_id":"Suburb01""#), "travel={travel}");

        let outfit = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":42,"method":"coop_set_outfit","params":{"section":2,"asset_path":"/Game/Blueprints/Clothing/ClothingItems/CI_Beanie01.CI_Beanie01","colors":[[1.0,0.2,0.2],[0.9,0.9,0.9],[0.2,0.4,1.0]]}}"#,
            &status,
        );
        assert!(outfit.contains("CI_Beanie01"), "outfit={outfit}");

        let drive = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":43,"method":"coop_drive_local_pawn","params":{"abs_pos":[120.0,45.0,88.0],"yaw_deg":90.0,"montage":"jump"}}"#,
            &status,
        );
        assert!(drive.contains(r#""result""#), "drive={drive}");

        let dec = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":44,"method":"coop_place_decoration","params":{"guid":"00000000000000000000000000000044","style_path":"/Game/Meshes/Decorations/ValentinesLunar/DS_StringLights_Hearts.DS_StringLights_Hearts","start_translation":[10.0,20.0,30.0],"end_location":[210.0,20.0,30.0],"length":200.0}}"#,
            &status,
        );
        assert!(dec.contains(r#""result""#), "dec={dec}");

        let coin = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":45,"method":"coop_collect_coin","params":{"coin_guid":"00000000000000000000000000000099"}}"#,
            &status,
        );
        assert!(coin.contains(r#""result""#), "coin={coin}");

        let blocked_cs = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":46,"method":"coop_trigger_cutscene","params":{"seq_name":"Sequence_Sledding"}}"#,
            &status,
        );
        assert!(blocked_cs.contains(r#""started":false"#), "blocked_cs={blocked_cs}");

        let story_cs = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":47,"method":"coop_trigger_cutscene","params":{"seq_name":"LS_Suburb01Intro"}}"#,
            &status,
        );
        assert!(story_cs.contains(r#""started":true"#), "story_cs={story_cs}");

        let voice = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":48,"method":"coop_relay_npc_voice","params":{"npc_class":"Character_Chuck_C","line_id":"seq01_chuck_wowbean","npc_pos":[0.0,0.0,0.0]}}"#,
            &status,
        );
        assert!(voice.contains("seq01_chuck_wowbean"), "voice={voice}");

        let gp = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":49,"method":"get_gameplay_sync_status"}"#,
            &status,
        );
        assert!(gp.contains(r#""streaming""#) && gp.contains(r#""cinematics""#), "gp={gp}");
        assert!(gp.contains(r#""proxies""#) && gp.contains(r#""decorations""#), "gp={gp}");
        assert!(gp.contains(r#""outfits""#) && gp.contains(r#""progression""#), "gp={gp}");

        let _ = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":50,"method":"coop_end_cutscene"}"#,
            &status,
        );
    }

    #[test]
    fn scenario_7_perf_telemetry_percentiles_and_reset_rpc() {
        let _guard = ui::COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let status = StatusView::default();

        let rst = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":60,"method":"reset_perf_telemetry"}"#,
            &status,
        );
        assert!(rst.contains(r#""reset":true"#), "rst={rst}");

        // Feed 100 deterministic samples: 1..=99 ms plus one 120.0ms hitch.
        for i in 1..=99 {
            boot::record_tick_perf_sample(i as f32, 0.25);
        }
        boot::record_tick_perf_sample(120.0, 1.5);

        let raw = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":61,"method":"get_perf_telemetry"}"#,
            &status,
        );
        let v: serde_json::Value = serde_json::from_str(&raw).expect("valid perf json");
        let res = &v["result"];
        assert_eq!(res["sample_count"], 100);
        assert_eq!(res["tick_ms_p50"], 50.0);
        assert_eq!(res["tick_ms_p95"], 95.0);
        assert_eq!(res["tick_ms_p99"], 99.0);
        assert_eq!(res["tick_ms_max"], 120.0);
        assert_eq!(res["tick_ms"]["p95"], 95.0);
        assert_eq!(res["hitches"]["over_100ms"], 1);
        assert!(res["decorations"]["pending_ue_spawns"].is_u64());

        // Verify `get_tick_telemetry` alias with `reset: true` clears window cleanly.
        let raw_reset = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":62,"method":"get_tick_telemetry","params":{"reset":true}}"#,
            &status,
        );
        let vr: serde_json::Value = serde_json::from_str(&raw_reset).unwrap();
        assert_eq!(vr["result"]["sample_count"], 100);

        let after_reset = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":63,"method":"get_perf_telemetry"}"#,
            &status,
        );
        let va: serde_json::Value = serde_json::from_str(&after_reset).unwrap();
        assert_eq!(va["result"]["sample_count"], 0);
        assert_eq!(va["result"]["tick_ms_max"], 0.0);
    }

    #[test]
    fn rpc_json_string_decodes_unicode_escapes_and_surrogate_pairs() {
        // RFC 8259 BMP escapes (CJK + Arabic + BMP dingbat) and UTF-16 surrogate pairs (Emoji).
        let raw = r#"{"message":"\ud83c\udf1f\u96ea\u3060\u308b\u307e\ud83c\udf84 joined \u0645\u0635\u0628\u0627\u062d\u2728\u30e9\u30a4\u30c8 \ud83c\udf85\ud83c\udf81","kind":"info"}"#;
        let decoded = extract_json_string_field(raw, "message").expect("decoded unicode message");
        assert_eq!(decoded, "🌟雪だるま🎄 joined مصباح✨ライト 🎅🎁");

        // Unpaired surrogates degrade cleanly to U+FFFD without panicking.
        let bad_surrogate = r#"{"message":"a\ud83cb\udfffc"}"#;
        assert_eq!(
            extract_json_string_field(bad_surrogate, "message").as_deref(),
            Some("a\u{FFFD}b\u{FFFD}c")
        );

        // End-to-end coop_show_toast dispatch stores decoded UTF-8 instead of literal `uXXXX`.
        let _guard = ui::COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let status = StatusView::default();
        let req = r#"{"jsonrpc":"2.0","id":64,"method":"coop_show_toast","params":{"message":"\ud83c\udf1f\u96ea\u3060\u308b\u307e joined \u0645\u0635\u0628\u0627\u062d","kind":"info"}}"#;
        let resp = dispatch_json_rpc_line(req, &status);
        let v: serde_json::Value = serde_json::from_str(&resp).expect("valid toast json");
        let active_msg = v["result"]["toasts"]["active"]["message"].as_str().unwrap_or("");
        assert_eq!(active_msg, "🌟雪だるま joined مصباح");
    }

    #[test]
    fn sandbox_rpc_parse_cheat_action_and_mod_toggle_roundtrip() {
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "grant_coins", "amount": 500})).unwrap(),
            CheatAction::GrantCoins { amount: 500 }
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "unlock_all_decorations"})).unwrap(),
            CheatAction::UnlockAllDecorations
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "unlock_all_outfits"})).unwrap(),
            CheatAction::UnlockAllOutfits
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "unlock_all_locations"})).unwrap(),
            CheatAction::UnlockAllLocations
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "fill_current_zone_cheer"})).unwrap(),
            CheatAction::FillCurrentZoneCheer
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "set_free_shopping", "enabled": true})).unwrap(),
            CheatAction::SetFreeShopping { enabled: true }
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "set_unlimited_lights", "enabled": true})).unwrap(),
            CheatAction::SetUnlimitedLights { enabled: true }
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "set_move_speed_multiplier", "scale_pct": 150})).unwrap(),
            CheatAction::SetMoveSpeedMultiplier { scale_pct: 150 }
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "summon_all_to_sender"})).unwrap(),
            CheatAction::SummonAllToSender
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "set_time_of_day", "time_of_day": "night"})).unwrap(),
            CheatAction::SetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset::Night)
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "set_time_of_day", "time_of_day": "AUTO"})).unwrap(),
            CheatAction::SetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset::Auto)
        );
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": "set_time_of_day", "time_of_day": "snowy"})).unwrap(),
            CheatAction::SetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset::Snowy)
        );
        assert!(parse_cheat_action(&serde_json::json!({"action": "set_time_of_day", "time_of_day": "bogus"})).is_err());
        assert_eq!(
            parse_cheat_action(&serde_json::json!({"action": {"GrantCoins": {"amount": 250}}})).unwrap(),
            CheatAction::GrantCoins { amount: 250 }
        );

        let _guard = ui::COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let status = StatusView::default();
        let _ = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":70,"method":"coop_set_preview_roster","params":{"roster":[{"peer_id":1,"display_name":"HostBean","is_host":true,"is_local":true},{"peer_id":2,"display_name":"Clara","is_host":false,"is_local":false}]}}"#,
            &status,
        );
        let mod_on = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":71,"method":"coop_set_peer_mod","params":{"peer_id":2,"enabled":true}}"#,
            &status,
        );
        let vm: serde_json::Value = serde_json::from_str(&mod_on).expect("valid mod_on json");
        assert_eq!(vm["result"]["admin_peers"], serde_json::json!([2]));
        assert_eq!(vm["result"]["local_is_sandbox_authorized"], true);

        let mod_off = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":72,"method":"coop_set_peer_mod","params":{"peer_id":2,"enabled":false}}"#,
            &status,
        );
        let vmo: serde_json::Value = serde_json::from_str(&mod_off).expect("valid mod_off json");
        assert_eq!(vmo["result"]["admin_peers"], serde_json::json!([]));

        let _ = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":73,"method":"coop_set_preview_roster","params":{"roster":null}}"#,
            &status,
        );
        let _ = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":74,"method":"coop_leave_session"}"#,
            &status,
        );
    }

    #[test]
    fn flight_mode_and_toggle_rpc_roundtrip() {
        let _guard = ui::COOP_UI_TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let status = boot::StatusView::default();
        let bad = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":80,"method":"set_flight_mode","params":{"mode":"plasma"}}"#,
            &status,
        );
        assert!(bad.contains("-32602"), "{bad}");

        let ok_gold = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":81,"method":"set_flight_mode","params":{"mode":"gold"}}"#,
            &status,
        );
        let vg: serde_json::Value = serde_json::from_str(&ok_gold).expect("valid gold json");
        assert_eq!(vg["result"]["flight_mode"], "gold");
        assert!(vg["result"]["active_local_sparkles"].is_u64());

        let tog = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":82,"method":"toggle_flight","params":{"enable":true}}"#,
            &status,
        );
        let vt: serde_json::Value = serde_json::from_str(&tog).expect("valid toggle json");
        assert_eq!(vt["result"]["flight_mode"], "gold");
        assert_eq!(vt["result"]["enabled"], true);
        assert!(vt["result"]["is_flying"].is_boolean());
        assert!(vt["result"]["is_boosting"].is_boolean());
        assert!(vt["result"]["active_local_sparkles"].is_u64());

        let ok_off = dispatch_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":83,"method":"set_flight_mode","params":{"mode":"off"}}"#,
            &status,
        );
        let vo: serde_json::Value = serde_json::from_str(&ok_off).expect("valid off json");
        assert_eq!(vo["result"]["flight_mode"], "off");
    }
}

fn parse_cheat_action(v: &serde_json::Value) -> Result<CheatAction, String> {
    if let Some(raw_obj) = v.get("action").filter(|a| a.is_object()) {
        if let Ok(parsed) = serde_json::from_value::<CheatAction>(raw_obj.clone()) {
            return Ok(parsed);
        }
    }
    if let Ok(parsed) = serde_json::from_value::<CheatAction>(v.clone()) {
        return Ok(parsed);
    }
    let Some(name) = v.get("action").and_then(|x| x.as_str()) else {
        return Err("Missing string or object param 'action'".to_string());
    };
    if let Ok(parsed) = serde_json::from_value::<CheatAction>(serde_json::Value::String(name.to_string())) {
        return Ok(parsed);
    }
    match name.trim().to_ascii_lowercase().as_str() {
        "grant_coins" | "add_coins" => {
            let amount = v
                .get("amount")
                .and_then(|x| x.as_u64())
                .ok_or_else(|| "Missing integer param 'amount' for grant_coins".to_string())?
                as u32;
            Ok(CheatAction::GrantCoins { amount })
        }
        "unlock_all_decorations" | "unlock_decorations" => Ok(CheatAction::UnlockAllDecorations),
        "unlock_all_outfits" | "unlock_outfits" | "unlock_all_clothing" => {
            Ok(CheatAction::UnlockAllOutfits)
        }
        "unlock_all_locations" | "unlock_all_towns" | "unlock_locations" => {
            Ok(CheatAction::UnlockAllLocations)
        }
        "fill_current_zone_cheer" | "fill_zone_cheer" | "fill_cheer" => {
            Ok(CheatAction::FillCurrentZoneCheer)
        }
        "set_free_shopping" | "free_shopping" => {
            let enabled = v
                .get("enabled")
                .and_then(|x| x.as_bool())
                .ok_or_else(|| "Missing boolean param 'enabled' for set_free_shopping".to_string())?;
            Ok(CheatAction::SetFreeShopping { enabled })
        }
        "set_unlimited_lights" | "unlimited_lights" => {
            let enabled = v
                .get("enabled")
                .and_then(|x| x.as_bool())
                .ok_or_else(|| {
                    "Missing boolean param 'enabled' for set_unlimited_lights".to_string()
                })?;
            Ok(CheatAction::SetUnlimitedLights { enabled })
        }
        "set_move_speed_multiplier" | "set_move_speed" | "move_speed" => {
            let scale_pct = v
                .get("scale_pct")
                .or_else(|| v.get("move_speed_pct"))
                .and_then(|x| x.as_u64())
                .ok_or_else(|| {
                    "Missing integer param 'scale_pct' for set_move_speed_multiplier".to_string()
                })? as u16;
            Ok(CheatAction::SetMoveSpeedMultiplier { scale_pct })
        }
        "summon_all_to_sender" | "summon_all" | "summon" => Ok(CheatAction::SummonAllToSender),
        "set_time_of_day" | "time_of_day" | "set_tod" | "tod" => {
            let raw = v
                .get("time_of_day")
                .or_else(|| v.get("preset"))
                .or_else(|| v.get("value"))
                .and_then(|x| x.as_str())
                .ok_or_else(|| {
                    "Missing string param 'time_of_day' (auto|day|evening|night|snowy)".to_string()
                })?;
            let preset = lutt_protocol::messages::TimeOfDayPreset::parse_str(raw).ok_or_else(
                || {
                    format!(
                        "Invalid time_of_day '{raw}' (expected auto|day|evening|night|snowy)"
                    )
                },
            )?;
            Ok(CheatAction::SetTimeOfDay(preset))
        }
        other => Err(format!("Unknown sandbox action: {other}")),
    }
}
