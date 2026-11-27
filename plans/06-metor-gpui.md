# Plan 06: extract `metor-gpui` from metor-panel

**Repository:** metor-io/metor, branched from PR #81, which has the latest panel UI work.
**Decisions:** D64, D65, D74, D77, D82.

`metor-gpui` holds the gpui primitives that metor-panel and the metor-ci web GUI (plan 08) share.
It is extracted from metor-panel, and the panel is migrated in the same change (D64), so there
is only ever one copy of each primitive.

## 1. Constraints

- **Builds for `wasm32-unknown-unknown` on stable.**
  - No `std::time::Instant`; use `web_time::Instant` (gpui already depends on `web-time`).
  - No filesystem or `dirs`, no threads, no stellarator, no wgpu device access, no native dialogs.
  - CI checks this with `cargo check -p metor-gpui --target wasm32-unknown-unknown`.
- **No persistence.**
  - Settings that the panel persists today (font, motion preference, theme) become plain
    globals in metor-gpui; the host app loads and saves them.
  - The panel keeps `config::save`. The web GUI uses `localStorage`.
- **No telemetry types.** Nothing from `metor_proto*`, `metor_db`, `temporal` or `plot_*`.
- **Same gpui fork.** gpui comes from metor-io/zed at the workspace rev, including the
  `[patch.crates-io]` chain. `backdrop_blur` exists only in the fork.
  - It is Metal-only. Elsewhere, including the web, it draws nothing, and `surface_bg()` stays
    opaque, as it already does on Linux.
  - metor-ci must pin the same rev (plan 08 §2).
- **Style.** Follows `libs/metor-panel/STYLE.md`:
  - Every color comes from `Theme`; no `Hsla` literals outside it.
  - `ui_px` for sizes that scale, `px` for hairlines.
  - `CONTROL_HEIGHT` 28, `CONTROL_RADIUS` 4, 12px control text.
  - Rust API Guidelines naming.

## 2. Contents

```
libs/metor-gpui/src/
  lib.rs          init(cx): register fonts, icon assets, theme and settings globals
  theme.rs        Theme (core tokens), palettes, ThemeRegistry, ActiveTheme, hex(), ui_px/ui_scale,
                  CONTROL_HEIGHT/RADIUS, state tokens (new, see below)
  fonts.rs        bundled IoskeleyMono, register_fonts, UiSettings { font_family, motion }
  icons.rs        IconAssets, Icon (+ CI icons: job, runner, webhook, queue, settings, dag, gantt,
                  cancel, rerun, log)
  motion.rs       Fade, durations, MotionPreference (reads UiSettings, web_time::Instant)
  button.rs       icon_button, pressable, header_button
  switch.rs       Switch
  text_field.rs   TextField on EntityInputHandler (D82)
  tooltip.rs      TooltipText
  scrollbar.rs    Scrollbar
  table.rs        Table<D: TableDelegate>, ColumnSort, measure(); optional row-tint hook
  tree.rs         JsonTree (from views/json_tree.rs)
  row.rs          row_base, tag_pill, row_label, row_value (from inspector/rows/mod.rs)
  popover.rs      readout_card (font size as a parameter)
  chord.rs        the transient chord-menu shell (transient/{mod,node}.rs; menu.rs stays in panel)
  side_tabs.rs    NEW stateless side_tab()/SideTabs, styled like panel's tab_bar render_tab
  modal.rs        NEW Modal + confirm dialog (there is no modal today)
  banner.rs       NEW inline status banner (e.g. "reconnecting…"); a toast is not needed in v1
  viewport.rs     Viewport + Zoomed (from views/dashboard/zoom.rs)
  timeline.rs     Interval, Navigation (from views/timeline/model.rs; unchanged)
  graph/          NEW GraphView (§4)
  gantt/          NEW Gantt (§5)
```

Stays in the panel:
- tiles, panes, pane header, drag, drag_chip, drag_relay
- the inspector and palette registry
- samples_table and the log panel
- the timeline view (mod, paint, interaction)
- plots, `backdrop.rs`, window controls, Bevy and all of `dynamic/`

### 2.1 Theme split

The panel's `theme.rs` is 1453 lines. It splits into two parts:

- **metor-gpui `Theme`**: the core tokens (bg, text, border, primary, selection and shadow
  levels), all 13 palettes, the registry, `ActiveTheme`, `surface_bg()`, `tab_sidebar_bg()` and
  `dim()`/`lerp_color`.
- **The panel's `PanelThemeExt`** trait on `Theme`: alarm, run-state, slot-state, gradient
  `Palette`, map, image and density colors. These need `metor_proto_wkt`.

New **state tokens** live in `Theme` so every palette has them. Default values derive from the
existing primary, positive and negative tokens:

```rust
pub struct StateColors { pub idle: Hsla, pub queued: Hsla, pub active: Hsla,
                         pub success: Hsla, pub failure: Hsla, pub cancelled: Hsla, pub skipped: Hsla }
```

These are generic on purpose. metor-ci maps job and task states onto them (plan 08), and the
panel can use them for sequence states later.

`FontSettings { config: PanelConfig }` becomes `UiSettings { font_family, motion }`, a plain
global. The panel copies its config into it at startup and saves it on change.

### 2.2 Side tabs

`tiles/tab_bar.rs` mixes the look with drag-and-drop, the motion rail and pane state. The look is
rebuilt as stateless elements:
- a 28px pill with radius 4 and a 1px border
- active: `bg_primary`, `border_primary` and `shadow_xs`
- inactive: transparent border and `text_secondary`; hover changes the background
- 12px label and an optional leading icon
- the column has 6px padding and a 2px gap, on `tab_sidebar_bg()`

```rust
pub fn side_tab(id: impl Into<ElementId>, label: impl Into<SharedString>) -> SideTab;
impl SideTab { fn icon(self, Icon) -> Self; fn active(self, bool) -> Self; fn disabled(self, bool) -> Self;
               fn on_click(self, impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self; }
pub fn side_tabs() -> Div;   // the styled column
```

The panel's `render_tab` then wraps `side_tab`, adding close, drag and the motion rail, so the two
apps look identical.

## 3. Panel migration

- Imports change from `crate::theme::…` to `metor_gpui::…` across about 100 files. Fields used
  through `DARK.x` keep their names.
- Telemetry color calls become `PanelThemeExt` methods, so call sites stay the same once the
  trait is in scope.
- `motion` and `theme` stop calling `config::save`. The panel observes `UiSettings` and saves.
- `TextField` users in the panel are checked after the port to `EntityInputHandler`; IME and
  clipboard now go through gpui.
- The panel's tests stay green, including the motion tests and the existing inspector and
  connection tests.
- Manual check: run the panel on macOS and Linux; tabs, palette, table and theme switching look
  unchanged.

## 4. `GraphView`

The widget is generic over the data it draws:

```rust
pub struct GraphNode { pub id: u64, pub label: SharedString, pub state: Option<StateTone>, pub size: Size<Pixels> }
pub struct GraphEdge { pub from: u64, pub to: u64, pub style: EdgeStyle }   // Solid | Dashed (e.g. parent links)
pub struct GraphModel { pub nodes: Vec<GraphNode>, pub edges: Vec<GraphEdge> }

pub struct GraphView { model, layout: Layout, viewport: Viewport, selected: Option<u64>, … }
// events: NodeClicked(u64), NodeHovered(Option<u64>)
```

**Layout** runs left to right in layers. It is computed on a background-free path, because there
are no threads on the web. It is cached by model hash and re-run only when the node/edge set
changes; state changes only repaint.

The first milestone is a **crate evaluation**. Criteria:
- builds for wasm32 on stable without threads
- maintained
- layered (Sugiyama) layout with crossing reduction
- edge routing points, or at least the layer and order assignment
- under 50 ms for 500 nodes and 1000 edges in a release build

Candidates to try: `rust-sugiyama`, `layout-rs`, and anything newer found then.

If none fits, write a hand-rolled layered layout of about 400 lines:
- longest-path layering
- dummy nodes for long edges
- barycenter crossing reduction, a few sweeps
- Brandes–Köpf-lite coordinate assignment
- cubic bezier edges through the dummy points

The result goes into this plan as an implementation note.

**Rendering** draws nodes as `Theme` pills (state dot, label, optional duration) and edges as
`canvas` paths with arrowheads. Pan is drag on the background. Zoom uses the wheel or pinch around
the cursor (`Viewport` + `Zoomed`). Fit-to-view runs on first show. Keyboard arrows move the
selection along edges.

**Tests:**
- layout: no overlaps, edges go left to right, deterministic output
- hit testing
- viewport math

## 5. `Gantt`

```rust
pub struct GanttLane { pub id: u64, pub label: SharedString, pub bars: SmallVec<[GanttBar; 1]> }
pub struct GanttBar  { pub start: i64, pub end: Option<i64>, pub tone: StateTone, pub faint: bool }  // µs since epoch; end None = running
pub struct GanttModel { pub lanes: Vec<GanttLane>, pub links: Vec<(u64, u64)> }
```

- One lane per item, in the order given. metor-ci orders them topologically.
- The horizontal axis is the panel's `Interval` and `Navigation` (zoom and shift), with a time
  ruler above.
- Running bars (`end: None`) extend to a **now** line. The view requests frames only while some
  bar is running.
- Faint bars show queued time.
- Optional dependency arrows from the end of one bar to the start of another.
- Lane labels sit in a fixed left gutter. Hovering a bar shows a tooltip; clicking emits
  `BarClicked(lane)`.

**Tests:** the time↔x mapping, auto-fit to the data range, and lane hit testing.

## 6. Milestones

1. **Crate skeleton and wasm.** The crate builds for both targets. Theme split, fonts, icons
   and `UiSettings`. Panel migrated to the theme, fonts and icons. Panel tests pass.
2. **Controls.** Buttons, switch, tooltip, scrollbar, table, tree, row, popover and chord. Panel
   migrated to them.
3. **`TextField` on `EntityInputHandler`.** Panel migrated.
4. **New pieces.** `side_tabs` (the panel's tab bar rebuilt on it), `modal`, `banner`,
   `viewport` and `timeline` model moves.
5. **`GraphView`.** Crate evaluation, then layout and rendering. An example in
   `examples/graph.rs` (native) with a 500-node DAG.
6. **`Gantt`.** Plus an example.
7. **Web smoke example.** `examples/web_gallery` built with gpui_web, single-threaded: sidebar,
   table, graph and Gantt render in a browser.

## 7. Risks

- **Fork drift.** metor-ci pins the same zed rev, and both repos bump it together.
- **The fork's gpui_web is unread.** Milestone 1 builds and runs a hello-world in the browser
  from the fork rev before anything else depends on it. The upstream checkout shows one canvas,
  one window, and WebGPU with a WebGL2 fallback.
- **Fonts on the web.** The bundled IoskeleyMono must load through gpui_web's canvas text
  system. Berkeley Mono is a desktop-only preference.
- **Panel churn on PR #81.** Rebase the extraction often while #81 is open, or land #81 first.

## 8. Implementation notes

Branch `metor-gpui` in metor-io/metor, based on 01f9c5be (PR #81). Commits:
858fda1a (M1), 64763bed (M2), 6331a25d (M3 and M4), e8e2fd17 (M5 to M7).

**M1 gate (the gpui_web hello-world).** It builds for wasm32 on stable (rustc 1.98), single-threaded.
`gpui_platform`'s default features are off, and the build-wide `--cfg=web_sys_unstable_apis` is
removed. It has **not** been shown rendering in a browser. Both `examples/hello_web` (bare gpui,
no metor-gpui) and `examples/web_gallery` fail in headless Chromium 157, which has no hardware
GPU:
- WebGPU is unavailable, so gpui_web falls back to WebGL2 on SwiftShader. On the first canvas
  resize, wgpu-core panics with `unreachable!("wait_indefinitely() should never timeout")` in
  `instance.rs:884`, while unconfiguring the surface. A browser cannot block.
- With `--enable-unsafe-webgpu`, gpui_web picks WebGPU, then the device is lost ("A valid
  external Instance reference no longer exists").

Both failures are in the fork's gpui_wgpu/wgpu, not in metor-gpui. Open question: retry on a real
GPU browser, or patch the fork's resize path. Neither nightly nor threads is needed.

**M1 to M4** went as planned; see the commit messages. Viewport and Zoomed moved to `viewport.rs`
with a per-viewport zoom range. Interval, Navigation and the tick helpers moved to `timeline.rs`.
TextField hosts name the edited field through a `TextFieldHost` trait. Theme gained a `scrim()`
token.

**M5 layout.** Hand-rolled, in `graph/layout.rs`, about 450 lines without tests. No crate
evaluation was recorded, and the hand-rolled version was kept. The pipeline:
1. DFS back-edge reversal.
2. Longest-path layering, with a pull-right pass for nodes whose out-degree exceeds their in-degree.
3. Dummy nodes for long edges.
4. Barycenter sweeps, keeping the order with the fewest crossings (a Fenwick-tree count).
5. Coordinate assignment by a weighted isotonic least-squares fit per layer, instead of
   Brandes–Köpf. Dummies are weighted so long edges run straight.

Index based, with no hashing, so the output is deterministic. Timing on a 500-node, 1000-edge
random DAG (20 layers) in release: a **1.1 ms median**, well under the 50 ms budget. The graph
example prints its layout time.

**Deviations:**
- `GraphNode` has an extra `detail: Option<SharedString>` field, used for a duration.
- `GraphView` adds `highlight()`. Arrow keys: right and left follow out and in edges, up and
  down move within a layer, and enter re-emits `NodeClicked`.
- Gantt is a single `gantt.rs`, not a `gantt/` directory. `lane_at` takes the lane height, since
  sizes scale with `ui_px`. Wheel zooms, horizontal wheel or drag pans, and `fit()` returns to
  `Navigation::Fit`.
- `Modal::confirm`'s cancel handler no longer needs `Clone`.
- `just gpui-gallery` builds the web gallery (wasm-release plus wasm-bindgen 0.2.129).

**Tests:**
- Layout: random graphs have no overlaps, routes run left to right, and the output is
  deterministic.
- Graph hit testing through the viewport.
- The viewport math.
- Gantt: time↔x round trip, range and auto-fit, and lane hit testing.

**Known failure:** `metor-panel` test `app::window_tests::cmd_w_closes_the_focused_panel_and_the_window_only_once_nothing_is_left` fails with `left: (2, 1)`, `right: (1, 2)`. It fails the same way at base 01f9c5be, so this branch did not cause it. The other 668 metor-panel tests pass.
