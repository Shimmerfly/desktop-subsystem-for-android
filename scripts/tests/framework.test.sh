#!/usr/bin/env bash
# The patched framework's tools and policy: the lock pins the published build each image is
# made from, the patches cover what it fetches and carry the shared recovery policy, the patch
# tool applies them exactly or stops, the collector describes the files for their image, and
# the recovery policy itself (a C++ test, built with the host's compiler). Building the
# framework is the "Framework build" workflow's job and is not run here; the image's half is in
# subsystems/dsa/guest/image/test_make_image.py.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

uv run subsystems/dsa/guest/framework/test_framework_lock.py
uv run subsystems/dsa/guest/framework/test_forced_density_patches.py
uv run subsystems/dsa/guest/framework/test_process_app_patches.py
uv run subsystems/dsa/guest/framework/test_network_programs_patches.py
uv run subsystems/dsa/guest/framework/test_services_beside_patches.py
uv run subsystems/dsa/guest/framework/test_agent_start_patches.py
uv run subsystems/dsa/guest/framework/test_installed_apps_scan_patches.py
uv run subsystems/dsa/guest/framework/test_zygote_collection_patches.py
uv run subsystems/dsa/guest/framework/test_two_zygotes_patches.py
uv run subsystems/dsa/guest/framework/test_start_heap_patches.py
uv run subsystems/dsa/guest/framework/test_start_without_home_patches.py
uv run subsystems/dsa/guest/framework/test_storage_ahead_patches.py
uv run subsystems/dsa/guest/framework/test_storage_opens_uncollected_patches.py
uv run subsystems/dsa/guest/framework/test_still_colours_patches.py
uv run subsystems/dsa/guest/framework/test_battery_level_patches.py
uv run subsystems/dsa/guest/framework/test_assistant_rest_patches.py
uv run subsystems/dsa/guest/framework/test_secure_layer_patches.py
uv run subsystems/dsa/guest/framework/test_window_id_patches.py
uv run subsystems/dsa/guest/framework/test_more_steps_beside_patches.py
uv run subsystems/dsa/guest/framework/test_apex_signatures_patches.py
uv run subsystems/dsa/guest/framework/test_apexd_ahead_patches.py
uv run subsystems/dsa/guest/framework/test_boot_record_patches.py
uv run subsystems/dsa/guest/framework/test_forced_density_views_patches.py
uv run subsystems/dsa/guest/framework/test_keep_focus_patches.py
uv run subsystems/dsa/guest/framework/test_overlay_density_patches.py
uv run subsystems/dsa/guest/framework/test_hidden_trim_patches.py
uv run subsystems/dsa/guest/framework/test_idle_window_patches.py
uv run subsystems/dsa/guest/framework/test_idle_renderengine_patches.py
uv run subsystems/dsa/guest/framework/test_idle_virtual_display_patches.py
uv run subsystems/dsa/guest/framework/test_still_vsync_patches.py
uv run subsystems/dsa/guest/framework/test_webview_zygote_patches.py
uv run subsystems/dsa/guest/framework/test_host_wifi_patches.py
uv run subsystems/dsa/guest/framework/test_microg_signature_patches.py
uv run subsystems/dsa/guest/framework/test_verifier_timeout_patches.py
uv run subsystems/dsa/guest/framework/test_host_language_patches.py
uv run subsystems/dsa/guest/framework/test_mouse_wheel_patches.py
uv run subsystems/dsa/guest/framework/test_mouse_place_patches.py
uv run subsystems/dsa/guest/framework/test_published.py
uv run subsystems/dsa/guest/framework/test_restore_program_patches.py
uv run subsystems/dsa/guest/framework/test_scrollbar_thumb_patches.py
uv run subsystems/dsa/guest/framework/test_keyboard_device_patches.py
uv run subsystems/dsa/guest/framework/test_pointer_capture_patches.py
uv run subsystems/dsa/guest/framework/test_return_size_patches.py
uv run subsystems/dsa/guest/framework/test_turn_size_patches.py
uv run subsystems/dsa/guest/framework/test_task_density_display_patches.py
uv run subsystems/dsa/guest/framework/test_caption_band_patches.py
uv run subsystems/dsa/guest/framework/test_lost_renderer_patches.py
uv run subsystems/dsa/guest/framework/test_recover_once_patches.py
uv run subsystems/dsa/guest/framework/test_client_target_patches.py
uv run subsystems/dsa/guest/framework/test_image_apps_code_patches.py
uv run subsystems/dsa/guest/framework/test_doze_wake_patches.py
uv run subsystems/dsa/guest/framework/test_free_heap_patches.py
uv run subsystems/dsa/guest/framework/test_collect_before_rest_patches.py
uv run subsystems/dsa/guest/framework/test_home_picture_patches.py
uv run subsystems/dsa/guest/framework/test_lock_owner_patches.py
uv run subsystems/dsa/guest/framework/test_servicemanager_patches.py
uv run subsystems/dsa/guest/framework/test_system_dialog_patches.py

out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT
c++ -std=c++17 -Wall -Wextra -Werror -I subsystems/dsa/guest/framework/recovery \
  subsystems/dsa/guest/framework/recovery/test_device_loss_recovery.cpp -o "$out/test_device_loss_recovery"
"$out/test_device_loss_recovery"

# The image release takes the artifacts the build keeps, by the same names.
grep -Fq 'name: framework-${{ matrix.android }}-${{ matrix.arch }}-${{ steps.pins.outputs.version }}' \
  .github/workflows/framework.yml
grep -Fq 'wanted+=("framework-$android-$arch-$version")' .github/workflows/release-image.yml
grep -Fq 'echo "args=--framework .scratch/framework" >> "$GITHUB_OUTPUT"' .github/workflows/release-image.yml
grep -Fq '${{ steps.framework.outputs.args }}' .github/workflows/release-image.yml
# A run for one version or architecture never displaces a waiting run for another.
grep -Fq "group: framework-\${{ github.ref }}-\${{ inputs.android || 'all' }}-\${{ inputs.arch || 'all' }}" \
  .github/workflows/framework.yml
echo "framework build: ok"
