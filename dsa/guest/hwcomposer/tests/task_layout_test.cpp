// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// The rules that split the freeform display into per-task frames.

#include <cstring>

#include "compose_request.h"
#include "task_layout.h"
#include "test_main.h"

using namespace dsa::hwc;

namespace {

const Rect kDisplay{0, 0, 1920, 1080};

std::vector<int64_t> layersOf(const Layout& layout, int32_t task) {
    for (const TaskLayers& t : layout.tasks) {
        if (t.task == task) {
            return t.layers;
        }
    }
    return {};
}

bool hasTask(const Layout& layout, int32_t task) {
    for (const TaskLayers& t : layout.tasks) {
        if (t.task == task) {
            return true;
        }
    }
    return false;
}

}  // namespace

TEST(fr4_an_app_has_drawn_at_its_size_when_a_drawn_layer_fills_the_task) {
    const Rect bounds{100, 100, 700, 600};
    // The old, smaller surface, and a solid colour that fills the task.
    const std::vector<LayerFill> beforeRedraw{{{100, 100, 500, 400}, true}, {bounds, false}};
    const std::vector<LayerFill> afterRedraw{{{100, 100, 500, 400}, true}, {bounds, true}};
    EXPECT_TRUE(!drawnAtSize(bounds, beforeRedraw));
    EXPECT_TRUE(drawnAtSize(bounds, afterRedraw));
    EXPECT_TRUE(!drawnAtSize(bounds, {}));
}

namespace {

constexpr uint64_t kOldLayout = 7;
constexpr uint64_t kNewLayout = 8;
const Rect kOldSize{0, 0, 400, 300};
const Rect kGrown{0, 0, 600, 500};

// A task whose first frame, at 400x300, filled it.
ResizeGate filledAt400x300() {
    ResizeGate gate;
    gate.decide(1, 0, 0, kOldSize, true, 0, kOldLayout);
    return gate;
}

}  // namespace

TEST(fr4_a_first_frame_goes_as_it_is) {
    ResizeGate gate;
    // Nothing to stretch yet: a dialog's first frame, not filling its task, goes.
    EXPECT_TRUE(gate.decide(1, 0, 0, kGrown, false, 0, kOldLayout) == ResizeGate::Decision::Post);
}

TEST(fr4_a_filling_task_is_held_until_its_app_draws_at_the_new_size) {
    ResizeGate gate = filledAt400x300();
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 1000, kOldLayout) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 1200, kOldLayout) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, true, 1250, kNewLayout) ==
                ResizeGate::Decision::Post);
    EXPECT_TRUE(!gate.nextDeadline());
}

TEST(fr4_a_filling_app_that_has_not_responded_stays_stretched_past_3_s) {
    ResizeGate gate = filledAt400x300();
    // An hour with its old layers unchanged: its frame, the old picture beside black, never goes.
    for (int64_t now = 0; now < 3600000; now += 500) {
        const ResizeGate::Decision decision =
            gate.decide(1, 400, 300, kGrown, false, now, kOldLayout);
        EXPECT_TRUE(decision == ResizeGate::Decision::Hold ||
                    decision == ResizeGate::Decision::HoldSlow);
    }
    // And the moment it fills the size, it does.
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, true, 3600000, kNewLayout) ==
                ResizeGate::Decision::Post);
}

TEST(fr4_a_filling_app_that_lays_out_with_margins_is_shown_after_settling) {
    ResizeGate gate = filledAt400x300();
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 1000, kOldLayout) ==
                ResizeGate::Decision::Hold);
    // It responds, without filling the task: not at once, in case more is on its way.
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 1100, kNewLayout) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.nextDeadline() == std::optional<int64_t>(1100 + ResizeGate::kSettleMs));
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 1100 + ResizeGate::kSettleMs - 1,
                            kNewLayout) == ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 1100 + ResizeGate::kSettleMs, kNewLayout) ==
                ResizeGate::Decision::PostSettled);
    EXPECT_TRUE(!gate.nextDeadline());
}

TEST(fr4_a_layout_still_changing_has_not_settled) {
    ResizeGate gate = filledAt400x300();
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 0, kNewLayout) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 400, kNewLayout + 1) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 800, kNewLayout + 1) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 900, kNewLayout + 1) ==
                ResizeGate::Decision::PostSettled);
}

TEST(fr4_a_dialog_style_task_keeps_updating_after_a_resize) {
    ResizeGate gate;
    // Its first frame did not fill the task, so there is no full frame to keep.
    gate.decide(1, 0, 0, kOldSize, false, 0, kOldLayout);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 10, kOldLayout) ==
                ResizeGate::Decision::Post);
    EXPECT_TRUE(gate.decide(1, 600, 500, kGrown, false, 20, kNewLayout) ==
                ResizeGate::Decision::Post);
    EXPECT_TRUE(!gate.nextDeadline());
}

TEST(fr4_a_task_that_settled_on_margins_keeps_updating_and_can_fill_again) {
    ResizeGate gate = filledAt400x300();
    gate.decide(1, 400, 300, kGrown, false, 0, kNewLayout);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, ResizeGate::kSettleMs, kNewLayout) ==
                ResizeGate::Decision::PostSettled);
    EXPECT_TRUE(gate.decide(1, 600, 500, kGrown, false, 1000, kNewLayout) ==
                ResizeGate::Decision::Post);
    // It fills the task again, so the next incomplete frame is held.
    EXPECT_TRUE(gate.decide(1, 600, 500, kGrown, true, 1100, kNewLayout) ==
                ResizeGate::Decision::Post);
    EXPECT_TRUE(gate.decide(1, 600, 500, kGrown, false, 1200, kNewLayout + 1) ==
                ResizeGate::Decision::Hold);
}

TEST(fr4_an_incomplete_frame_of_the_same_size_does_not_replace_a_full_one_until_it_settles) {
    ResizeGate gate = filledAt400x300();
    // An app recreated at the end of a drag: its surface is gone, a small layer remains.
    EXPECT_TRUE(gate.decide(1, 400, 300, kOldSize, false, 1000, kNewLayout) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.decide(1, 400, 300, kOldSize, false, 1200, kNewLayout) ==
                ResizeGate::Decision::Hold);
    // Its full frame arrives before it settles.
    EXPECT_TRUE(gate.decide(1, 400, 300, kOldSize, true, 1300, kOldLayout) ==
                ResizeGate::Decision::Post);
    // One that stays that way is its layout now.
    gate.decide(1, 400, 300, kOldSize, false, 2000, kNewLayout);
    EXPECT_TRUE(gate.decide(1, 400, 300, kOldSize, false, 2000 + ResizeGate::kSettleMs,
                            kNewLayout) == ResizeGate::Decision::PostSettled);
}

TEST(fr4_a_slow_app_is_logged_once_rather_than_shown) {
    ResizeGate gate = filledAt400x300();
    gate.decide(2, 0, 0, kOldSize, true, 0, kOldLayout);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, 0, kOldLayout) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.decide(2, 400, 300, kGrown, false, 100, kOldLayout) ==
                ResizeGate::Decision::Hold);
    EXPECT_TRUE(gate.nextDeadline() == std::optional<int64_t>(ResizeGate::kSlowMs));
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, ResizeGate::kSlowMs, kOldLayout) ==
                ResizeGate::Decision::HoldSlow);
    EXPECT_TRUE(gate.decide(1, 400, 300, kGrown, false, ResizeGate::kSlowMs + 1, kOldLayout) ==
                ResizeGate::Decision::Hold);
    // The next look is for the task not logged yet; with none left, nothing is asked for.
    EXPECT_TRUE(gate.nextDeadline() == std::optional<int64_t>(100 + ResizeGate::kSlowMs));
    gate.forget(2);
    EXPECT_TRUE(!gate.nextDeadline());
}

TEST(fr4_each_new_size_of_a_drag_starts_its_wait_anew) {
    ResizeGate gate = filledAt400x300();
    // A drag that keeps moving ahead of an app that answers each size late: its answers are
    // never taken for a settled layout, however long the drag takes.
    int64_t now = 0;
    for (int32_t step = 0; step < 100; ++step, now += 300) {
        const Rect size{0, 0, 600 + step, 500};
        EXPECT_TRUE(gate.decide(1, 400, 300, size, false, now, kNewLayout + step) ==
                    ResizeGate::Decision::Hold);
    }
    EXPECT_TRUE(now > ResizeGate::kSlowMs);
}

TEST(fr4_clipping_or_moving_an_old_surface_is_not_the_app_responding) {
    LayerFill surface;
    surface.frame = Rect{100, 100, 900, 700};
    surface.drawn = true;
    surface.bufferWidth = 800;
    surface.bufferHeight = 600;
    LayerFill colour;
    colour.frame = Rect{100, 100, 900, 700};
    const uint64_t before = drawnGeometry(Rect{100, 100, 900, 700}, {surface, colour});

    // The task shrank and SurfaceFlinger clips the surface; a solid colour changes nothing.
    surface.frame = Rect{100, 100, 500, 400};
    colour.frame = Rect{100, 100, 500, 400};
    EXPECT_TRUE(drawnGeometry(Rect{100, 100, 500, 400}, {surface, colour}) == before);

    // The task moved, its surface with it.
    surface.frame = Rect{300, 300, 700, 600};
    EXPECT_TRUE(drawnGeometry(Rect{300, 300, 700, 600}, {surface}) == before);

    // The app drew at another size, or moved its window inside the task.
    surface.bufferWidth = 400;
    surface.bufferHeight = 300;
    EXPECT_TRUE(drawnGeometry(Rect{300, 300, 700, 600}, {surface}) != before);
    LayerFill moved = surface;
    moved.frame = Rect{320, 300, 720, 600};
    EXPECT_TRUE(drawnGeometry(Rect{300, 300, 700, 600}, {moved}) !=
                drawnGeometry(Rect{300, 300, 700, 600}, {surface}));
}

TEST(fr4_an_old_surface_clipped_to_a_shrunken_task_is_not_drawn_at_its_size) {
    const Rect shrunk{100, 100, 500, 400};
    // SurfaceFlinger clips the 800x600 surface to the task: its frame fills the bounds, and it
    // shows the top left 400x300 of the buffer, pixel for pixel.
    LayerFill clipped;
    clipped.frame = shrunk;
    clipped.drawn = true;
    clipped.bufferWidth = 800;
    clipped.bufferHeight = 600;
    clipped.cropWidth = 400;
    clipped.cropHeight = 300;
    EXPECT_TRUE(!drawnAtSize(shrunk, {clipped}));

    // Once the app has drawn at the size, all of a buffer of that size.
    LayerFill redrawn = clipped;
    redrawn.bufferWidth = 400;
    redrawn.bufferHeight = 300;
    EXPECT_TRUE(drawnAtSize(shrunk, {redrawn}));

    // A surface an app scales to its window (a game at a fixed size) has drawn at it.
    LayerFill scaled = clipped;
    scaled.cropWidth = 800;
    scaled.cropHeight = 600;
    EXPECT_TRUE(drawnAtSize(shrunk, {scaled}));

    // A layer whose buffer is not known counts by its frame.
    LayerFill unknown;
    unknown.frame = shrunk;
    unknown.drawn = true;
    EXPECT_TRUE(drawnAtSize(shrunk, {unknown}));
}

TEST(fr3_a_layer_inside_one_task_goes_to_that_task) {
    const std::vector<Task> tasks{{1, {100, 100, 900, 700}}, {2, {1000, 100, 1800, 700}}};
    const std::vector<LayerPlacement> layers{
        {10, 1, {100, 100, 900, 700}},
        {20, 2, {1000, 100, 1800, 700}},
        {21, 3, {1200, 300, 1400, 400}},
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10}));
    EXPECT_EQ(layersOf(layout, 2), (std::vector<int64_t>{20, 21}));
    EXPECT_TRUE(layout.unassigned.empty());
}

TEST(fr3_layers_no_task_contains_are_never_sent) {
    // A wallpaper covering the display, and a layer straddling the window's edge.
    const std::vector<Task> tasks{{1, {100, 100, 900, 700}}};
    const std::vector<LayerPlacement> layers{
        {1, 0, kDisplay},
        {10, 1, {100, 100, 900, 700}},
        {11, 2, {800, 600, 1000, 800}},
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10}));
    EXPECT_EQ(layout.unassigned, (std::vector<int64_t>{1, 11}));
}

TEST(fr3_without_tasks_nothing_is_sent) {
    const std::vector<LayerPlacement> layers{{1, 0, kDisplay}, {2, 1, {0, 0, 10, 10}}};
    const Layout layout = assignLayersToTasks(layers, {}, kDisplay);
    EXPECT_TRUE(layout.tasks.empty());
    EXPECT_EQ(layout.unassigned, (std::vector<int64_t>{1, 2}));
}

TEST(fr3_a_window_over_another_keeps_its_own_surface) {
    // Task 2's window lies wholly inside task 1's, above it.
    const std::vector<Task> tasks{{1, {0, 0, 1600, 1000}}, {2, {400, 300, 1000, 800}}};
    const std::vector<LayerPlacement> layers{
        {10, 1, {0, 0, 1600, 1000}},
        {20, 2, {400, 300, 1000, 800}},
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10}));
    EXPECT_EQ(layersOf(layout, 2), (std::vector<int64_t>{20}));
}

TEST(fr3_a_popup_goes_to_the_window_just_below_it) {
    // Both popups lie inside both windows; each belongs to the window beneath it in z.
    const std::vector<Task> tasks{{1, {0, 0, 1600, 1000}}, {2, {400, 300, 1000, 800}}};
    const std::vector<LayerPlacement> layers{
        {10, 1, {0, 0, 1600, 1000}},
        {11, 2, {500, 400, 700, 500}},
        {20, 3, {400, 300, 1000, 800}},
        {21, 4, {600, 500, 800, 600}},
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10, 11}));
    EXPECT_EQ(layersOf(layout, 2), (std::vector<int64_t>{20, 21}));
}

TEST(fr3_an_otherwise_ambiguous_layer_goes_to_the_smaller_task) {
    const std::vector<Task> tasks{{1, {0, 0, 1600, 1000}}, {2, {400, 300, 1000, 800}}};
    const std::vector<LayerPlacement> layers{{30, 1, {500, 400, 700, 500}}};
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 2), (std::vector<int64_t>{30}));
    EXPECT_TRUE(!hasTask(layout, 1));
}

TEST(fr3_layers_keep_their_z_order_within_a_task) {
    const std::vector<Task> tasks{{5, {100, 100, 900, 700}}};
    const std::vector<LayerPlacement> layers{
        {3, 7, {200, 200, 300, 300}},
        {1, 2, {100, 100, 900, 700}},
        {2, 5, {150, 150, 250, 250}},
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 5), (std::vector<int64_t>{1, 2, 3}));
}

TEST(fr3_a_window_partly_off_the_display_still_gets_its_layers) {
    // SurfaceFlinger may place the layer beyond the display's edge; only the visible part
    // has to lie inside the task.
    const std::vector<Task> tasks{{7, {-40, -10, 600, 400}}};
    const std::vector<LayerPlacement> layers{{1, 1, {-40, -10, 600, 400}}};
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 7), (std::vector<int64_t>{1}));
}

TEST(fr3_tasks_without_layers_are_left_out_of_the_layout) {
    const std::vector<Task> tasks{{1, {100, 100, 900, 700}}, {2, {1000, 100, 1800, 700}}};
    const std::vector<LayerPlacement> layers{{10, 1, {100, 100, 900, 700}}};
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layout.tasks.size(), 1u);
    EXPECT_TRUE(hasTask(layout, 1));
}

TEST(fr3_the_registry_keeps_the_latest_bounds) {
    TaskRegistry registry;
    EXPECT_TRUE(registry.update(4, {0, 0, 10, 10}));
    EXPECT_TRUE(!registry.update(4, {0, 0, 10, 10}));
    EXPECT_TRUE(registry.update(4, {5, 5, 20, 20}));
    EXPECT_TRUE(registry.update(2, {1, 1, 2, 2}));
    const std::vector<Task> tasks = registry.tasks();
    EXPECT_EQ(tasks.size(), 2u);
    EXPECT_EQ(tasks[0].id, 2);
    EXPECT_TRUE(tasks[1].bounds == (Rect{5, 5, 20, 20}));
    EXPECT_TRUE(registry.remove(4));
    EXPECT_TRUE(!registry.remove(4));
    EXPECT_EQ(registry.tasks().size(), 1u);
}

TEST(fr3_each_task_gets_its_own_display) {
    TaskDisplays displays(1, 10);
    const auto a = displays.acquire(30);
    const auto b = displays.acquire(31);
    EXPECT_TRUE(a && b);
    EXPECT_EQ(a->displayId, 1u);
    EXPECT_EQ(b->displayId, 2u);
    EXPECT_TRUE(a->created && b->created);
}

TEST(fr3_a_task_keeps_its_display_until_it_ends) {
    TaskDisplays displays(1, 10);
    displays.acquire(30);
    const auto again = displays.acquire(30);
    EXPECT_TRUE(again);
    EXPECT_EQ(again->displayId, 1u);
    EXPECT_TRUE(!again->created);
    EXPECT_EQ(displays.release(30), std::optional<uint32_t>(1u));
    EXPECT_TRUE(!displays.find(30));
    EXPECT_TRUE(!displays.release(30));
}

TEST(fr3_a_freed_display_is_paired_again) {
    TaskDisplays displays(1, 10);
    displays.acquire(30);
    displays.acquire(31);
    displays.release(30);
    const auto next = displays.acquire(32);
    EXPECT_EQ(next->displayId, 1u);
    EXPECT_EQ(displays.pairings(),
              (std::vector<std::pair<int32_t, uint32_t>>{{31, 2u}, {32, 1u}}));
}

TEST(fr3_no_display_is_paired_when_all_are_taken) {
    TaskDisplays displays(1, 2);
    displays.acquire(1);
    displays.acquire(2);
    EXPECT_TRUE(!displays.acquire(3));
}

TEST(fr3_two_tasks_at_one_place_cannot_be_told_apart) {
    // Android's freeform launch gives every new task the same default place. With identical
    // bounds both surfaces match both tasks exactly, so every layer goes to one task and the
    // other gets none: the agent has to move tasks apart.
    const Rect place{686, 53, 1234, 1027};
    const std::vector<Task> tasks{{4, place}, {5, place}};
    const std::vector<LayerPlacement> layers{{40, 1, place}, {50, 2, place}};
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 4), (std::vector<int64_t>{40, 50}));
    EXPECT_TRUE(!hasTask(layout, 5));
}

TEST(fr3_a_task_moved_apart_gets_its_own_layers_and_keeps_its_display) {
    const Rect place{686, 53, 1234, 1027};
    const Rect moved{0, 0, 548, 974};
    TaskRegistry registry;
    TaskDisplays displays(1, 10);
    registry.update(4, place);
    registry.update(5, place);
    const auto before = displays.acquire(5);

    // The agent moves task 5 and reports its new bounds; its surface follows.
    EXPECT_TRUE(registry.update(5, moved));
    const std::vector<LayerPlacement> layers{
        {40, 1, place},
        {50, 2, moved},
        {51, 3, {100, 200, 300, 260}},
    };
    const Layout layout = assignLayersToTasks(layers, registry.tasks(), kDisplay);
    EXPECT_EQ(layersOf(layout, 4), (std::vector<int64_t>{40}));
    EXPECT_EQ(layersOf(layout, 5), (std::vector<int64_t>{50, 51}));
    EXPECT_TRUE(layout.unassigned.empty());

    const auto after = displays.acquire(5);
    EXPECT_TRUE(before && after);
    EXPECT_EQ(after->displayId, before->displayId);
    EXPECT_TRUE(!after->created);
}

TEST(fr3_a_surface_not_yet_at_its_task_new_place_goes_to_no_other_task) {
    // Between the agent's report and the window manager's move, the surface is still at the
    // old place, which no task's bounds hold any more: it is left out, not given to a
    // neighbour.
    const std::vector<Task> tasks{{4, {0, 0, 548, 974}}, {5, {548, 0, 1096, 974}}};
    const std::vector<LayerPlacement> layers{
        {40, 1, {0, 0, 548, 974}},
        {50, 2, {686, 53, 1234, 1027}},
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 4), (std::vector<int64_t>{40}));
    EXPECT_TRUE(!hasTask(layout, 5));
    EXPECT_EQ(layout.unassigned, (std::vector<int64_t>{50}));
}

TEST(fr3_task_frames_are_composed_relative_to_the_task_origin) {
    ComposeInput surface;
    surface.colorBuffer = 0x80000007u;
    surface.frame = {100, 80, 1180, 800};
    surface.crop = {0, 0, 1080, 720};
    surface.blendMode = 2;
    ComposeInput popup;
    popup.colorBuffer = 0x80000009u;
    popup.frame = {300, 200, 500, 300};
    popup.crop = {0, 0, 200, 100};
    ComposeInput dim;
    dim.mode = ComposeMode::SolidColor;
    dim.colorBuffer = 1234;
    dim.frame = {100, 80, 1180, 800};
    dim.color[3] = 128;

    const Rect bounds{100, 80, 1180, 800};
    const std::vector<uint8_t> bytes = buildComposeRequest(6, 77, bounds, {surface, popup, dim});
    EXPECT_EQ(bytes.size(), sizeof(WireComposeDeviceV2) + 3 * sizeof(WireComposeLayer));

    WireComposeDeviceV2 header;
    std::memcpy(&header, bytes.data(), sizeof(header));
    EXPECT_EQ(header.version, 2u);
    EXPECT_EQ(header.displayId, 6u);
    EXPECT_EQ(header.targetHandle, 77u);
    EXPECT_EQ(header.numLayers, 3u);

    WireComposeLayer layers[3];
    std::memcpy(layers, bytes.data() + sizeof(header), sizeof(layers));
    EXPECT_EQ(layers[0].cbHandle, 0x80000007u);
    EXPECT_EQ(layers[0].composeMode, 2);
    EXPECT_EQ(layers[0].displayFrame.left, 0);
    EXPECT_EQ(layers[0].displayFrame.top, 0);
    EXPECT_EQ(layers[0].displayFrame.right, 1080);
    EXPECT_EQ(layers[0].displayFrame.bottom, 720);
    EXPECT_EQ(layers[0].crop.right, 1080.0f);
    EXPECT_EQ(layers[0].blendMode, 2);
    EXPECT_EQ(layers[1].displayFrame.left, 200);
    EXPECT_EQ(layers[1].displayFrame.top, 120);
    EXPECT_EQ(layers[1].displayFrame.right, 400);
    EXPECT_EQ(layers[1].displayFrame.bottom, 220);
    // A solid colour has no buffer behind it.
    EXPECT_EQ(layers[2].cbHandle, 0u);
    EXPECT_EQ(layers[2].composeMode, 3);
    EXPECT_EQ(layers[2].color.a, 128);
}

TEST(fr4_a_task_buffers_follow_the_task_not_the_display) {
    // A phone-shaped window on a monitor at 200%, on a large square display.
    const Rect square{0, 0, 2880, 2880};
    const BufferSize first = taskBufferSize({}, square, 824, 1464);
    EXPECT_EQ(first.width, 1024);
    EXPECT_EQ(first.height, 1536);
}

TEST(nfr1_a_task_buffers_overshoot_the_task_by_less_than_a_quarter_step) {
    // FLO's window on the owner's PC, 1.0.1-dev.42: 717x1239 took 1024x1536 buffers (6.0 MiB
    // each) when they rounded to 512.
    const Rect display{0, 0, 2880, 1800};
    const BufferSize buffers = taskBufferSize({}, display, 717, 1239);
    EXPECT_EQ(buffers.width, 768);
    EXPECT_EQ(buffers.height, 1280);
    EXPECT_TRUE(buffers.width * buffers.height * 4 <= 4 * 1024 * 1024);
    // A side that is already a whole step takes no more.
    EXPECT_TRUE(taskBufferSize({}, display, 768, 1280) == buffers);
}

TEST(fr4_resizing_a_task_within_a_step_keeps_its_buffers) {
    BufferSize buffers = taskBufferSize({}, kDisplay, 600, 400);
    EXPECT_EQ(buffers.width, 768);
    EXPECT_EQ(buffers.height, 512);
    // A drag through many sizes, smaller and larger.
    const int64_t sizes[][2] = {{610, 405}, {580, 390}, {760, 500}, {768, 512}, {700, 300}};
    for (const auto& size : sizes) {
        const BufferSize next = taskBufferSize(buffers, kDisplay, size[0], size[1]);
        EXPECT_TRUE(next == buffers);
        buffers = next;
    }
}

TEST(fr4_a_task_past_its_buffers_gets_the_next_step_in_that_direction) {
    const BufferSize buffers = taskBufferSize({768, 512}, kDisplay, 770, 500);
    EXPECT_EQ(buffers.width, 1024);
    EXPECT_EQ(buffers.height, 512);
}

TEST(fr4_a_maximised_task_gets_buffers_no_longer_than_the_display) {
    const Rect square{0, 0, 2880, 2880};
    const BufferSize buffers = taskBufferSize({1024, 1536}, square, 2880, 1700);
    EXPECT_EQ(buffers.width, 2880);
    EXPECT_EQ(buffers.height, 1792);
}

TEST(fr4_a_window_made_much_smaller_gives_its_buffers_back) {
    const Rect square{0, 0, 2880, 2880};
    const BufferSize restored = taskBufferSize({2880, 1792}, square, 824, 1464);
    EXPECT_EQ(restored.width, 1024);
    EXPECT_EQ(restored.height, 1536);
    // Less than twice what it needs stays, so a drag does not remake it back and forth.
    EXPECT_TRUE(taskBufferSize({1536, 1024}, kDisplay, 1000, 1000) ==
                (BufferSize{1536, 1024}));
}

TEST(fr4_a_task_larger_than_the_display_gets_buffers_that_hold_it) {
    const BufferSize buffers = taskBufferSize({1920, 1080}, kDisplay, 2000, 900);
    EXPECT_EQ(buffers.width, 2000);
    EXPECT_EQ(buffers.height, 1024);
    // Once they hold it, they stay.
    EXPECT_TRUE(taskBufferSize(buffers, kDisplay, 1990, 1000) == buffers);
}

TEST(fr4_a_resized_task_is_composed_into_the_top_left_of_its_buffers) {
    // The task moved and grew; its layers land at its own origin in the larger buffer, so
    // the frame fills exactly the task's size from (0, 0).
    const Rect bounds{300, 200, 1000, 700};
    std::vector<ComposeInput> inputs(1);
    inputs[0].mode = ComposeMode::Device;
    inputs[0].colorBuffer = 7;
    inputs[0].frame = bounds;
    inputs[0].crop = FRect{0, 0, 700, 500};
    const std::vector<uint8_t> request = buildComposeRequest(0, 9, bounds, inputs);
    WireComposeDeviceV2 header;
    std::memcpy(&header, request.data(), sizeof(header));
    EXPECT_EQ(header.targetHandle, 9u);
    WireComposeLayer layer;
    std::memcpy(&layer, request.data() + sizeof(header), sizeof(layer));
    EXPECT_EQ(layer.displayFrame.left, 0);
    EXPECT_EQ(layer.displayFrame.top, 0);
    EXPECT_EQ(layer.displayFrame.right, 700);
    EXPECT_EQ(layer.displayFrame.bottom, 500);
}

TEST(fr4_a_frame_missing_a_layer_does_not_replace_a_tasks_last_frame) {
    EXPECT_TRUE(leavesLastFrame(/*layerMissing=*/true, /*hasFrame=*/true));
    // A first frame goes as it is, and a whole frame always goes.
    EXPECT_TRUE(!leavesLastFrame(/*layerMissing=*/true, /*hasFrame=*/false));
    EXPECT_TRUE(!leavesLastFrame(/*layerMissing=*/false, /*hasFrame=*/true));
}

TEST(fr3_content_stays_attached_until_the_window_is_gone_as_its_task_ends) {
    const Rect bounds{300, 200, 1000, 700};
    LayerFill app;
    app.frame = bounds;
    app.drawn = true;
    LayerFill background;
    background.frame = bounds;
    background.drawn = false;

    // The app's surface is gone and only the task's background is left: the window keeps the
    // app's last frame and closes with it.
    EXPECT_TRUE(leavesLastFrameUndrawn({background}, /*hasFrame=*/true));
    EXPECT_TRUE(leavesLastFrameUndrawn({}, /*hasFrame=*/true));
    // A surface faded out entirely shows nothing either.
    LayerFill faded = app;
    faded.alpha = 0.0f;
    EXPECT_TRUE(leavesLastFrameUndrawn({background, faded}, /*hasFrame=*/true));

    // A frame that shows the app goes, and a first frame always goes.
    EXPECT_TRUE(!leavesLastFrameUndrawn({background, app}, /*hasFrame=*/true));
    LayerFill dimmed = app;
    dimmed.alpha = 0.5f;
    EXPECT_TRUE(!leavesLastFrameUndrawn({dimmed}, /*hasFrame=*/true));
    EXPECT_TRUE(!leavesLastFrameUndrawn({background}, /*hasFrame=*/false));
}

TEST(nfr1_a_task_without_layers_lets_go_of_its_buffers_only_after_a_while) {
    // Minimized at t = 10 s: its two buffers stay through a moment without layers (an
    // activity being replaced) and go once it has had none for the delay.
    EXPECT_TRUE(!releaseDue(10'000, 10'000, 2'000));
    EXPECT_TRUE(!releaseDue(10'000, 11'999, 2'000));
    EXPECT_TRUE(releaseDue(10'000, 12'000, 2'000));
    EXPECT_TRUE(releaseDue(10'000, 600'000, 2'000));
    // A task that has a layer keeps them, however long it has been shown.
    EXPECT_TRUE(!releaseDue(0, 600'000, 2'000));
}

TEST(nfr1_the_client_target_is_let_go_after_a_while_without_client_composition) {
    // SurfaceFlinger last composed a video's pictures itself at t = 10 s: the client target
    // stays through a pause between such frames, and goes once there has been none for the
    // delay.
    EXPECT_TRUE(clientTargetHeld(10'000, 10'000, 2'000));
    EXPECT_TRUE(clientTargetHeld(10'000, 11'999, 2'000));
    EXPECT_TRUE(!clientTargetHeld(10'000, 12'000, 2'000));
    EXPECT_TRUE(!clientTargetHeld(10'000, 600'000, 2'000));
    // Never composed by SurfaceFlinger, or already let go: nothing to hold.
    EXPECT_TRUE(!clientTargetHeld(0, 600'000, 2'000));
}

TEST(nfr1_a_client_frame_asks_for_the_frame_that_frees_the_client_target) {
    ClientTargetUse use(2'000);
    // Nothing composed by SurfaceFlinger yet: nothing held, no frame owed.
    EXPECT_TRUE(!use.held(1'000));
    EXPECT_TRUE(!use.refreshAt());
    EXPECT_TRUE(!use.letGo(1'000));

    // A client frame at t = 10 s, which the host may not have seen (it was reconnecting): it
    // holds SurfaceFlinger's buffers all the same, so the frame at the end of the delay is owed.
    use.presented(true, 10'000);
    // Frames without client composition after it change nothing.
    use.presented(false, 10'500);
    EXPECT_TRUE(use.held(10'500));
    EXPECT_TRUE(use.refreshAt() && *use.refreshAt() == 12'000);
    EXPECT_TRUE(!use.letGo(11'999));

    // The owed frame lets go once, and owes nothing more.
    const std::optional<int64_t> since = use.letGo(12'000);
    EXPECT_TRUE(since && *since == 2'000);
    EXPECT_TRUE(!use.held(12'000));
    EXPECT_TRUE(!use.refreshAt());
    EXPECT_TRUE(!use.letGo(20'000));

    // The next client frame starts over.
    use.presented(true, 30'000);
    EXPECT_TRUE(use.refreshAt() && *use.refreshAt() == 32'000);
}

namespace {

// An app overlay window: reported like a task, with the frame of its surface.
Task overlay(int32_t id, const Rect& frame) { return Task{id, frame, true}; }

constexpr int32_t kLyrics = 0x40000001;
constexpr int32_t kFilter = 0x40000002;

}  // namespace

TEST(fr41_an_overlays_layer_goes_to_the_overlay_not_to_the_task_under_it) {
    // Floating lyrics over a player's window.
    const Rect lyrics{158, 82, 666, 220};
    const std::vector<Task> tasks{{1, {100, 0, 900, 700}}, overlay(kLyrics, lyrics)};
    const std::vector<LayerPlacement> layers{
        {10, 1, {100, 0, 900, 700}},
        {11, 2, {300, 300, 500, 400}},
        {30, 9, lyrics},
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10, 11}));
    EXPECT_EQ(layersOf(layout, kLyrics), (std::vector<int64_t>{30}));
    EXPECT_TRUE(layout.unassigned.empty());
    for (const TaskLayers& t : layout.tasks) {
        EXPECT_TRUE(t.overlay == (t.task == kLyrics));
    }
}

TEST(fr41_an_overlay_outside_every_task_has_a_frame_of_its_own) {
    const Rect lyrics{1300, 82, 1808, 220};
    const std::vector<Task> tasks{{1, {100, 0, 900, 700}}, overlay(kLyrics, lyrics)};
    const std::vector<LayerPlacement> layers{{10, 1, {100, 0, 900, 700}}, {30, 9, lyrics}};
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, kLyrics), (std::vector<int64_t>{30}));
    EXPECT_TRUE(layout.unassigned.empty());
}

TEST(fr41_a_tasks_layer_under_an_overlay_stays_the_tasks) {
    // A popup of the task lies inside the overlay's frame, below the overlay.
    const Rect lyrics{200, 100, 800, 400};
    const std::vector<Task> tasks{{1, {100, 0, 900, 700}}, overlay(kLyrics, lyrics)};
    const std::vector<LayerPlacement> layers{
        {10, 1, {100, 0, 900, 700}},
        {11, 2, {300, 200, 500, 300}},
        {30, 9, lyrics},
        {31, 10, {300, 200, 500, 300}},
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10, 11}));
    // What lies above the overlay's surface inside it is the overlay's.
    EXPECT_EQ(layersOf(layout, kLyrics), (std::vector<int64_t>{30, 31}));
}

TEST(fr41_an_overlay_its_app_is_moving_keeps_its_layer) {
    // The app dragged it 40 pixels on; the agent's report is still a frame behind.
    const Rect reported{158, 82, 666, 220};
    const Rect now{198, 122, 706, 260};
    const std::vector<Task> tasks{{1, {100, 0, 900, 700}}, overlay(kLyrics, reported)};
    const std::vector<LayerPlacement> layers{{10, 1, {100, 0, 900, 700}}, {30, 9, now}};
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10}));
    EXPECT_EQ(layersOf(layout, kLyrics), (std::vector<int64_t>{30}));
    for (const TaskLayers& t : layout.tasks) {
        if (t.task == kLyrics) {
            // Composed from where its surface is, so the picture is whole.
            EXPECT_TRUE(t.bounds == now);
        }
    }
}

TEST(fr41_a_moving_overlay_never_takes_a_tasks_own_surface) {
    // A task of exactly the overlay's size: its surface is not the overlay's.
    const std::vector<Task> tasks{{1, {100, 100, 608, 238}}, overlay(kLyrics, {900, 82, 1408, 220})};
    const std::vector<LayerPlacement> layers{{10, 1, {100, 100, 608, 238}}};
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10}));
    EXPECT_TRUE(!hasTask(layout, kLyrics));
}

TEST(fr41_two_overlays_each_get_their_own_layer) {
    const Rect ball{50, 50, 150, 150};
    const Rect panel{150, 50, 550, 450};
    const std::vector<Task> tasks{overlay(kLyrics, ball), overlay(kLyrics + 5, panel)};
    const std::vector<LayerPlacement> layers{{30, 9, ball}, {31, 10, panel}};
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    EXPECT_EQ(layersOf(layout, kLyrics), (std::vector<int64_t>{30}));
    EXPECT_EQ(layersOf(layout, kLyrics + 5), (std::vector<int64_t>{31}));
}

TEST(fr41_an_overlay_that_covers_the_display_is_composed_over_every_task) {
    const std::vector<Task> tasks{
        {1, {100, 100, 900, 700}}, {2, {1000, 100, 1800, 700}}, overlay(kFilter, kDisplay)};
    const std::vector<LayerPlacement> layers{
        {1, 0, kDisplay},  // the home activity, under the tasks
        {10, 1, {100, 100, 900, 700}},
        {20, 2, {1000, 100, 1800, 700}},
        {40, 9, kDisplay},  // the filter
    };
    const Layout layout = assignLayersToTasks(layers, tasks, kDisplay);
    // It gets no frames of its own, so the host can open no window for it.
    EXPECT_TRUE(!hasTask(layout, kFilter));
    EXPECT_EQ(layout.screen, (std::vector<int64_t>{40}));
    EXPECT_EQ(layersOf(layout, 1), (std::vector<int64_t>{10}));
    EXPECT_EQ(layersOf(layout, 2), (std::vector<int64_t>{20}));
    EXPECT_TRUE(coversDisplay({-10, -10, 2000, 1200}, kDisplay));
    EXPECT_TRUE(!coversDisplay({0, 0, 1920, 1079}, kDisplay));
}

TEST(fr41_a_display_wide_layer_is_composed_over_tasks_only_for_a_reported_overlay) {
    const std::vector<Task> tasks{{1, {100, 100, 900, 700}}};
    const std::vector<LayerPlacement> layers{
        {1, 0, kDisplay}, {10, 1, {100, 100, 900, 700}}, {40, 9, kDisplay}};
    // No overlay reported: a display-wide layer is nobody's, as before.
    EXPECT_TRUE(assignLayersToTasks(layers, tasks, kDisplay).screen.empty());
    // One reported, but its layer is gone: the layer under the tasks is never taken for it.
    const std::vector<Task> withFilter{{1, {100, 100, 900, 700}}, overlay(kFilter, kDisplay)};
    const std::vector<LayerPlacement> under{{1, 0, kDisplay}, {10, 1, {100, 100, 900, 700}}};
    EXPECT_TRUE(assignLayersToTasks(under, withFilter, kDisplay).screen.empty());
}

TEST(fr41_an_overlay_of_one_rgba_layer_is_shown_from_its_own_buffer) {
    const Rect lyrics{158, 82, 666, 220};
    OverlaySurface whole;
    whole.frame = lyrics;
    whole.rgbaBuffer = true;
    whole.bufferWidth = 508;
    whole.bufferHeight = 138;
    whole.cropRight = 508;
    whole.cropBottom = 138;
    EXPECT_TRUE(showsOwnBuffer(lyrics, {whole}));

    // Anything the host would have to compose is composed: two layers, another format or a
    // layer SurfaceFlinger draws, a scaled or cropped buffer, a turned or faded layer.
    EXPECT_TRUE(!showsOwnBuffer(lyrics, {whole, whole}));
    EXPECT_TRUE(!showsOwnBuffer(lyrics, {}));
    OverlaySurface other = whole;
    other.rgbaBuffer = false;
    EXPECT_TRUE(!showsOwnBuffer(lyrics, {other}));
    other = whole;
    other.bufferWidth = 1016;
    other.cropRight = 1016;
    EXPECT_TRUE(!showsOwnBuffer(lyrics, {other}));
    other = whole;
    other.cropLeft = 10;
    EXPECT_TRUE(!showsOwnBuffer(lyrics, {other}));
    other = whole;
    other.transform = 4;
    EXPECT_TRUE(!showsOwnBuffer(lyrics, {other}));
    other = whole;
    other.alpha = 0.5f;
    EXPECT_TRUE(!showsOwnBuffer(lyrics, {other}));
    other = whole;
    other.frame = {158, 82, 600, 220};
    EXPECT_TRUE(!showsOwnBuffer(lyrics, {other}));
}

TEST(fr41_the_registry_keeps_whether_a_task_is_an_overlay) {
    TaskRegistry registry;
    EXPECT_TRUE(registry.update(kLyrics, {158, 82, 666, 220}, true));
    EXPECT_TRUE(!registry.update(kLyrics, {158, 82, 666, 220}, true));
    EXPECT_TRUE(registry.update(1, {0, 0, 400, 300}));
    const std::vector<Task> tasks = registry.tasks();
    EXPECT_EQ(tasks.size(), static_cast<size_t>(2));
    EXPECT_TRUE(!tasks[0].overlay && tasks[0].id == 1);
    EXPECT_TRUE(tasks[1].overlay && tasks[1].id == kLyrics);
}

TEST(fr3_a_plain_report_asks_for_no_frame) {
    // A report with the bounds the task had (a new title, the focus) costs no frame of the
    // whole display; a window that needs the task's frame asks for it (RequestTaskFrame).
    EXPECT_TRUE(!reportAsksForFrame(false));
    // New bounds: the window's frame follows the task's new place at once.
    EXPECT_TRUE(reportAsksForFrame(true));
}

TEST(fr3_a_frame_request_sends_the_tasks_last_frame) {
    // The last frame was composed into the second target, 22.
    const uint32_t targets[2] = {11, 22};
    EXPECT_EQ(lastPostedTarget(true, true, targets, 1), static_cast<uint32_t>(22));
    // The last frame was composed into the first, 11.
    EXPECT_EQ(lastPostedTarget(true, true, targets, 0), static_cast<uint32_t>(11));
    // A task whose frames all go into one target has no second.
    const uint32_t one[2] = {11, 0};
    EXPECT_EQ(lastPostedTarget(true, true, one, 0), static_cast<uint32_t>(11));
    // None composed since the targets were made again.
    EXPECT_EQ(lastPostedTarget(true, true, targets, -1), static_cast<uint32_t>(0));
}

TEST(nfr1_a_task_composes_every_frame_into_one_buffer_while_the_host_keeps_up) {
    // A host that waits for its window's copy before a composition: the first frame, and every
    // one after, goes into the target the last one is in.
    EXPECT_EQ(composeTargetSlot(true, -1, 0, 5000), 0);
    EXPECT_EQ(composeTargetSlot(true, 0, 0, 5000), 0);
    EXPECT_EQ(composeTargetSlot(true, 0, 0, 5016), 0);
    // Back to one after a while in two: the one the last frame is in.
    EXPECT_EQ(composeTargetSlot(true, 1, 3000, 3000), 1);
}

TEST(nfr1_a_host_that_does_not_wait_for_its_copies_gets_two_buffers_in_turn) {
    // So it can copy one while the next is composed, as every host did before.
    EXPECT_EQ(composeTargetSlot(false, -1, 0, 5000), 0);
    EXPECT_EQ(composeTargetSlot(false, 0, 0, 5000), 1);
    EXPECT_EQ(composeTargetSlot(false, 1, 0, 5016), 0);
    EXPECT_EQ(idleTargetSlot(false, 0, 0, 9000), -1);
    EXPECT_EQ(idleTargetSlot(false, 1, 0, 9000), -1);
}

TEST(nfr1_a_host_still_copying_brings_the_second_buffer_back_for_a_while) {
    // Found busy at 1000: frames go into the two in turn until 1000 + kSecondTargetKeepMs.
    const int64_t until = 1000 + kSecondTargetKeepMs;
    EXPECT_EQ(composeTargetSlot(true, 0, until, 1016), 1);
    EXPECT_EQ(composeTargetSlot(true, 1, until, 1032), 0);
    EXPECT_EQ(idleTargetSlot(true, 0, until, 1032), -1);
    EXPECT_EQ(kSecondTargetKeepMs, 2000);
}

TEST(nfr1_the_second_buffer_goes_once_the_host_has_kept_up) {
    const int64_t until = 3000;
    // The one the last frame is not in goes; the one it is in stays, so a frame request can
    // send it again.
    EXPECT_EQ(idleTargetSlot(true, 0, until, 3000), 1);
    EXPECT_EQ(idleTargetSlot(true, 1, until, 3500), 0);
    // Nothing composed yet: nothing to let go of.
    EXPECT_EQ(idleTargetSlot(true, -1, until, 3500), -1);
}

TEST(fr3_a_frame_request_sends_nothing_old_when_there_is_no_frame) {
    const uint32_t targets[2] = {11, 22};
    // Nothing posted on this connection yet: a new frame is asked for instead.
    EXPECT_EQ(lastPostedTarget(false, true, targets, 0), static_cast<uint32_t>(0));
    // The display is gone from the host (a new connection).
    EXPECT_EQ(lastPostedTarget(true, false, targets, 0), static_cast<uint32_t>(0));
    // An overlay shown from its app's own buffer has no composed frame to send again.
    const uint32_t none[2] = {0, 0};
    EXPECT_EQ(lastPostedTarget(true, true, none, 0), static_cast<uint32_t>(0));
}

TEST(fr4_the_display_grows_to_what_the_host_asks) {
    // Booted at 3840 for monitors that need 4096: the host asks, and both sides grow.
    EXPECT_TRUE(grownDisplaySize(BufferSize{3840, 3840}, 4096, 4096) == (BufferSize{4096, 4096}));
}

TEST(fr4_the_display_never_shrinks) {
    // A smaller size, or one longer on one side only, keeps every side at least as long.
    EXPECT_TRUE(grownDisplaySize(BufferSize{4096, 4096}, 2880, 2880) == (BufferSize{4096, 4096}));
    EXPECT_TRUE(grownDisplaySize(BufferSize{5000, 2000}, 4096, 4096) == (BufferSize{5000, 4096}));
    // Nothing asked on a side leaves it.
    EXPECT_TRUE(grownDisplaySize(BufferSize{2880, 2880}, 0, -1) == (BufferSize{2880, 2880}));
}

TEST(fr4_the_display_grows_no_further_than_16384) {
    EXPECT_TRUE(grownDisplaySize(BufferSize{3840, 3840}, 23040, 20000) ==
                (BufferSize{kMaxDisplaySide, kMaxDisplaySide}));
    EXPECT_EQ(kMaxDisplaySide, 16384);
}

int main() { return ::dsa::test::runAll(); }
