#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod cli;
mod lang;
mod update;

use backend::AppState;
use tauri::{Emitter, Manager, WindowEvent};

fn main() {
    let lang = lang::init();
    tauri::Builder::default()
        // strings.js picks its table from this before any module runs (#64)
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("lang")
                .js_init_script(format!("window.__DM_LANG = {lang:?};"))
                .build(),
        )
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            backend::app_info,
            backend::check_update,
            backend::install_update,
            backend::update_outcome,
            backend::open_release,
            backend::list_disks,
            backend::journal_status,
            backend::plan_clone,
            backend::run_clone,
            backend::plan_move,
            backend::run_move,
            backend::preos_status,
            backend::preos_cancel,
            backend::preos_rearm,
            backend::plan_media,
            backend::run_media,
            backend::reboot_preos,
            backend::plan_alloc,
            backend::run_alloc,
            backend::plan_split,
            backend::run_split,
            backend::plan_merge,
            backend::run_merge,
            backend::plan_backup,
            backend::run_backup,
            backend::image_info,
            backend::plan_restore,
            backend::run_restore,
            backend::schedule_list,
            backend::plan_schedule_add,
            backend::run_schedule_add,
            backend::plan_schedule_run,
            backend::run_schedule_run,
            backend::plan_schedule_remove,
            backend::run_schedule_remove,
            backend::list_root_dirs,
            backend::plan_create,
            backend::run_create,
            backend::plan_delete,
            backend::run_delete,
            backend::plan_format,
            backend::run_format,
            backend::plan_resize,
            backend::run_resize,
            backend::plan_copy,
            backend::run_copy,
            backend::plan_convert,
            backend::run_convert,
            backend::plan_check,
            backend::run_check,
            backend::plan_fsconvert,
            backend::run_fsconvert,
            backend::plan_recluster,
            backend::run_recluster,
            backend::plan_wipe,
            backend::run_wipe,
            backend::scan_recover,
            backend::run_recover,
            backend::plan_recover,
            backend::align_check,
            backend::plan_prop,
            backend::run_prop,
            backend::resume_move,
            backend::cancel_run,
            backend::open_logs,
            backend::make_diag,
            backend::fix_pagefile,
            backend::fix_hibernation,
            backend::delete_shadows,
            backend::reboot,
            backend::cancel_reboot,
            backend::force_exit,
        ])
        // closing the window during a run asks first; the frontend calls force_exit
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let running = backend::run_in_progress(&window.state::<AppState>());
                if running {
                    api.prevent_close();
                    let _ = window.emit("confirm-close", ());
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
