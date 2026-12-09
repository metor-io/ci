# Plan 24: Orthogonal edge routing

The family graph (plan 13) draws each edge as its own smooth curve. That works for a handful of
jobs and falls apart on a wide family:

- **Every edge finds its own way through the same 48 px gap**, so lines overlap, cross where
  they needn't, and run over box headers (build → images crossing #366's header).
- **Nothing groups.** Five edges out of one job are five curves that happen to start at the same
  point, not one line that splits.
- **Edges attach at a box's vertical centre**, which moves whenever an expanded box changes
  height.

This plan replaces the curves with **orthogonal routing**: edges bend at right angles only in the
gaps between columns, with rounded corners. Each edge reaches the right height on a vertical
track and then fans out, and edges that belong together merge into one bus. The node layout
(layering, ordering, placement) stays the same; only routing and painting change.

Decisions: D251–D270.

## 0. Background

The algorithm is Georg Sander's orthogonal hyperedge routing for layered graphs (*Layout of
Directed Hypergraphs with Orthogonal Hyperedges*, GD 2003). ELK Layered's orthogonal router
does the same thing (its `OrthogonalRoutingGenerator`; see also Kiel's *Drawing Layered
Hypergraphs*, report 1404). The core idea is that in a layered drawing, every bend can happen in
the gap between two layers. So routing breaks into one small, independent problem per gap:

1. Group the edges crossing the gap into **buses**. A bus is a set of sources on the left and
   targets on the right, joined by one vertical trunk.
2. Give each bus a **track**: an x position in the gap. Two buses whose trunks overlap in height
   need different tracks, and the order between them decides how many crossings there are. Sander
   turns this into cycle breaking on a "who goes left of whom" graph.
3. **Size the gap** to fit its tracks.

Alternatives that were ruled out: libavoid (orthogonal connector and hyperedge routing by
Wybrow, Marriott and Stuckey), which routes around obstacles anywhere in an editor and is more
than a layered drawing needs; Microsoft's MSAGL ordered bundles (Pupyrev et al.), which bundle
by ink minimisation for general layouts; and Graphviz `splines=ortho`, which ignores ports and
draws poorly.

## 1. API (D268)

In `metor-gpui/src/graph/layout.rs`:

```rust
/// One node to place.
pub struct NodeSpec {
    pub id: u64,
    pub width: f32,
    pub height: f32,
    /// Where edges attach, as an offset from the node's top (D259).
    pub port: f32,
}

/// One edge to route. Edges merge into a bus only when their `bundle` keys match (D255).
pub struct EdgeSpec {
    pub from: u64,
    pub to: u64,
    pub bundle: u32,
}

/// One edge's own path, for focus and navigation; shared parts are painted from `segments`.
pub struct Route {
    pub from: u64,
    pub to: u64,
    /// The corners of an orthogonal polyline, unrounded: source port, then a pair of points per
    /// bend, then the target port.
    pub points: Vec<(f32, f32)>,
    pub reversed: bool,
}

/// One piece of drawn edge geometry, painted once with rounded corners (D264).
pub struct Segment {
    /// The corners of an orthogonal polyline.
    pub points: Vec<(f32, f32)>,
    pub bundle: u32,
}

pub struct Layout {
    pub nodes: Vec<Placement>,
    pub routes: Vec<Route>,
    pub segments: Vec<Segment>,
    /// One per drawn target port and bundle: where an arrowhead goes, pointing right.
    pub arrows: Vec<Arrow>,
    pub width: f32,
    pub height: f32,
}

pub struct Arrow {
    pub at: (f32, f32),
    pub bundle: u32,
    /// The target's id, so focus can brighten its arrows.
    pub to: u64,
}
```

`Layout::compute(nodes: &[NodeSpec], edges: &[EdgeSpec], spacing: Spacing)`. In `GraphView`,
`GraphEdge`'s style becomes the bundle key (`EdgeStyle as u32`). Plain nodes pass
`port = height / 2`, and group boxes pass `HEADER / 2`, whether they're collapsed or expanded.

`Spacing` gains `track_gap: 8.0` (D257) and `corner: 6.0` (D258). `layer_gap` (48) becomes the
minimum gap width (D256).

## 2. Ports and placement (D259, D260)

- **Ports.** A node's edges leave from `(x + width, y + port)` and enter at `(x, y + port)`. A
  group box's edges sit in its header row, so they stay put when the box expands or collapses.
- **Placement aligns ports, not centres.** `place_vertically` and `align_layer` solve for each
  node's port height `p`. Separation becomes
  `p[next] - port[next] >= p[prev] - port[prev] + height[prev] + node_gap`. Dummies have
  `port = 0` and height 0, as now.
- **Snapping.** After placement, any edge whose two ends differ by less than `2 × corner`
  (12 px) is a small jog that would draw as an ugly S. A pass in layer order snaps such a
  pair straight by moving one end, but only when the move keeps the separation constraints
  and doesn't open a new jog on another of that node's edges. Dummies move first, and then nodes
  with one neighbour on that side. The pass is deterministic and runs twice (down and up).

## 3. Long edges (D261)

When several edges skip columns from the **same source with the same bundle key**, they share
one lane (one dummy per layer) for as long as they share the path. In `Graph::build`, layer
`l`'s dummy for `(source, bundle)` serves every edge of that group whose target lies beyond `l`.
An edge leaves the lane in the gap before its target's layer, as a branch of that gap's bus.
Lanes from different sources stay `node_gap` apart, as dummies are now.

Reversed edges get no dummies (§5).

## 4. Routing one gap (D253–D257, D262, D263)

Routing runs after placement, gap by gap. Column x positions come out of it, because a gap's
width depends on how many tracks it has.

### 4.1 Gap edges

The edges crossing gap `i` are consecutive pairs `(a, b)` along each chain, with `a` in layer
`i` and `b` in layer `i + 1`. Either end may be a dummy. Each pair carries its edge's bundle
key, and duplicate pairs (two edges sharing a lane, §3) collapse into one.

### 4.2 Buses: the merge rule (D254, D255)

Every gap edge goes into exactly one bus. A bus `S × T` is valid only when **every source in S
has a gap edge to every target in T with the same key**, so a bus never implies an edge that
doesn't exist. Fan-outs (|S| = 1) and fan-ins (|T| = 1) are always valid.

Finding a minimum cover by bicliques is NP-hard, so the cover is built greedily, per key:

1. Candidates come from each source `a`: let `T` be `a`'s uncovered targets and `S` every
   source whose uncovered targets include all of `T`. They also come from each target, the same
   way mirrored.
2. Take the candidate covering the most uncovered edges. Ties go to the first in input order.
   Mark its edges covered, and repeat until no uncovered edge is left.

Above 500 edges in one gap, only stars are used (plain fan-outs and fan-ins), to keep the
greedy cover's cost bounded.

### 4.3 Stubs, trunks and straight buses

- **Stubs belong to ports.** Each `(port, side, key)` in the gap gets one horizontal stub, from
  the port to the farthest track any of its buses uses. A source in two buses has one stub with
  a tee at the nearer track, never two overlapping lines.
- **Trunks belong to buses.** A trunk is vertical on its track, from its highest to its lowest
  port.
- A bus whose ports all have the same height is a **straight bus**. It needs no trunk and no
  track, and it draws as a horizontal line.

### 4.4 Track order (D262)

For buses `u` and `v` whose trunks overlap in height, the cost of placing `u` to the left of
`v` is:

```
c(u < v) = |targets(u) whose height falls in v's span| + |sources(v) whose height falls in u's span|
```

Each of these is one crossing: u's target stubs run right across v's trunk, and v's source stubs
run left across u's trunk.

- **Critical conflict.** If one of `u`'s target stubs and one of `v`'s source stubs sit at the
  same height, putting `u` left would lay them on top of each other between the two tracks. That
  reads as a false connection, so `c(u < v)` gets a weight of 1000 (ELK's name for this case).
- Build a graph with one arc per overlapping pair, from the cheaper-left bus to the other,
  weighted by the difference in cost. Ties take input order.
- Break cycles with Eades–Lin–Smyth greedy, dropping the lightest arcs.
- Each bus's slot is its longest-path depth in what's left, so buses that don't overlap can share
  a slot.

### 4.5 Gap width and track position (D256, D257, D263)

- `margin = corner + ARROW + 3 = 16`, so each stub has room for a corner and, on the target
  side, an arrowhead.
- `width = max(layer_gap, 2 × margin + (slots − 1) × track_gap)`.
- The block of slots is centred in the gap: slot `k` sits at
  `gap_start + (width − (slots − 1) × track_gap) / 2 + k × track_gap`.

### 4.6 Output

For each bus, its trunk becomes a `Segment` and each port's stub another, ending on the trunk.

- **Rounded tees (D266).** Where a stub meets a trunk's end, the stub ends in an L into the
  trunk, rounded like any corner. Where a stub meets a trunk mid-way, or a trunk branches off
  a stub that runs past it, the branch gets two shoulder pieces, short L's of length `corner`,
  one curving each way. These are soft tees, with no dots.
- **Routes.** Each edge's `Route` is assembled from its stubs and trunks, gap by gap, with
  horizontal runs through the columns.

## 5. Back edges (D267)

Edges reversed to break a cycle loop around the nodes in between:

- Leave the source's right port.
- Turn onto a track in the source's outgoing gap. The vertical run to the channel is a
  one-source bus spanning from the port to the channel's height, so it takes part in §4.4.
- Run along a **channel above or below** every node in the layers it spans.
- Come back down a track in the target's incoming gap, and enter the target's left port.

The side is the one whose horizontal run crosses fewer route segments, and **below on ties**.
Channels on each side stack `track_gap` apart, starting `node_gap` from the nearest node, and
the layout's bounds grow to include them. A reversed edge whose source is in the last layer gets
a trailing gap for its track.

## 6. Painting (D258, D264–D266)

In `mod.rs`, `paint_stroke` becomes `paint_polyline(points, dashed, color)`. For each corner it
draws a line, then an arc of radius `min(corner, half the shorter adjacent segment)`, as a cubic
with the circle constant 0.5523. It scales with zoom like everything else.

Paint order:
1. Every `Segment`, once each, in `axis_color`, dashed when its bundle is `EdgeStyle::Dashed`.
2. Every `Arrow`, in the same colour.
3. **Focus (D265):** the full `Route` of each edge touching the hovered or selected node is
   painted on top in `text_secondary` with its own dash pattern, along with its arrows. The rest
   of a shared bus stays dim.

Inside a group, the same code paints the inner layout's segments, offset into the box (D252).

## 7. In metor-ci

- **Rev bump** once the metor branch is pushed. `family.rs` and `graph.rs` keep using
  `GraphEdge`; nothing in the GUI changes shape.
- **Demo (D270):** `example/jobs/wide-family.toml`, a root that spawns a family to exercise
  every case:
  - a fan-out from one job to five,
  - a fan-in from four jobs into one,
  - a complete group of two builds and three tests, where each test depends on both builds,
  - an almost-complete group that must not merge,
  - edges that skip a column, both parent→child (dashed) and `depends_on` (solid).

  The example README gets a line for it.

## 8. Tests (D269)

Random-graph invariants, extending `random_graphs_are_well_formed` and
`output_is_deterministic`. Random edges get bundle keys 0 and 1.

- Every `Route` and `Segment` is axis-aligned with no zero-length pieces.
- Vertical pieces lie only within gaps, or in back-edge channels.
- No route or segment enters the inside of a node box other than its own ends.
- Overlapping trunks in one gap are at least `track_gap` apart.
- **No false edges:** for every bus, every source × target pair is a real gap edge with that
  bus's key, and no two buses with different keys share a segment.
- No two segments from different stubs lie on top of each other (the critical conflict).
- Each route starts at its source port and ends at its target port.
- Equal input gives bit-identical output.

## 9. Milestone

One milestone, on metor branch **`sphw/graph-routing`**, stacked on `sphw/gpui-ui-polish`, with
a path dependency here while it's built (D251):

1. The `NodeSpec.port` and `EdgeSpec` API, placement that aligns ports, and the snap pass.
2. Shared lanes for long edges.
3. Gap routing: buses, the merge rule, track order, gap widths and output.
4. Back edges.
5. Painting and focus in `mod.rs`.
6. Tests. Then `cargo test -p metor-gpui` and clippy in metor, outside ci's nix shell.
7. The demo job. The user checks it in the browser, pushes the metor branch, and then the rev is
   bumped here.

## Implementation notes

### The milestone, as built (in progress)

On metor branch `sphw/graph-routing` (worktree `../metor-graph-routing`), with a path
dependency here on branch `graph-routing`. The routing lives in a new `graph/route.rs`, and
`graph/layout.rs` keeps layering, ordering and placement.

What was built as planned: `EdgeSpec`, `NodeSpec.port`, `Segment` and `Arrow`; placement of ports;
the snap pass; shared lanes; per-gap buses with the greedy biclique cover; Sander's track order
with Eades–Lin–Smyth; gaps sized to their tracks; loops for back edges; deduplicated segments
with corner and shoulder pieces; painting each segment once with the focused routes on top; and
`example/jobs/wide-family.toml`.

Small choices and deviations:

- **Ports round to whole pixels** after straightening, pushing a node down where rounding
  would crowd the one above it. Least-squares placement left near-equal heights that drew as
  hairline jogs, and once broke orthogonality outright.
- **Lane straightening** (an addition to D260): before the snap pass, each long edge's lane tries
  to sit at one height, preferring the source's port height, then the target's, then the lane's
  median. It moves only where every dummy along the lane has room in its layer. A dummy that one
  chain has settled stays put for the chains that share it. Without this, lanes stepped at every
  gap. Lanes blocked by a node part of the way still step.
- **Straight buses** (every end at one height) take no track. Back-edge buses always take one.
- **The leading and trailing gaps** are 0 wide unless a back edge needs a track there.
- **Arrows point right** at every target port, including where a back edge arrives, since every
  edge enters its target's left side.
- **Paint batching:** neighbouring strokes with one colour and dash style share a path.
- **Known limitations:**
  - Two edges of different bundles that share a port overlap on their stubs.
  - A stub shared by two buses crosses the nearer trunk as a plain crossing, not a tee.
  - If two buses form an X between aligned ports, both orders conflict and the stubs overlap.
    ELK splits a segment there; this doesn't yet.
  - Tees leave a faint cusp at high zoom.
- **After the first look in the browser (D271–D274):** complete-group buses and rounded
  shoulders made junctions hard to read. A stub passing through a trunk looked like a star, a tee
  had a cusp, and a crossing looked the same as a join. Buses are now plain fan-outs and
  fan-ins, chosen greedily by size (ties to sources, then input order). Tees are square. A
  vertical piece breaks for 3.5 px each side where a horizontal crosses it, unless some edge of
  the same bundle turns at that point. Parent links are filtered in `Family::links`. Two
  fan-outs into the same targets now draw as a ladder: two trunks joined at each shared target
  stub.
- **Tests:** random-graph invariants (orthogonality, ports, no bends in columns, no box
  intrusions, track spacing, determinism). A cover test checks that every bus is complete and
  covers each edge once. There are also unit tests for the cover, corners, tees, fan-outs and
  back-edge channels.
