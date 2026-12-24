# TermPDF control socket reference

How to read this reference
1. Read `skills/termpdf/SKILL.md` first for routing and safety rules.
2. Use this file when you need the exact JSON schema, field ranges, or event behavior.

MUST rules
- MUST send one JSON object per line over the Unix socket.
- MUST use the document generation returned by `state` for `expected_generation` when requests can race with reload.
- MUST treat coordinates as displayed-page PDF points from the bottom-left, with a zero-based page index.
- MUST keep the socket directory private and connect only to a local Unix socket.

## Launch

```sh
runtime_dir="${XDG_RUNTIME_DIR:-$HOME/.cache}"
install -d -m 700 "$runtime_dir/termpdf"
termpdf document.pdf --watch --control-socket "$runtime_dir/termpdf/viewer.sock"
```

The socket is optional and disabled by default. The parent directory must be owned by the current user and grant no group or world permissions. The canonical socket path must fit within the platform limit enforced by TermPDF. A shared sticky directory such as `/tmp` is not an acceptable parent.

The protocol is newline-delimited JSON. Every command and event carries `schema: "termpdf.control.v1"` in the implementation's responses. Only one client is accepted. The socket is not a network service.

## Requests

### State

```json
{"command":"state"}
```

Use this before navigation. The response contains the loaded path, opaque `generation`, page count, displayed page boxes, current page, zoom, viewport area, and terminal cell geometry.

### Ping

```json
{"command":"ping"}
```

The response is a `pong` event.

### Goto

```json
{
  "command":"goto",
  "page_index":0,
  "x":100.0,
  "y":200.0,
  "expected_generation":"<generation>",
  "anchor":0.40,
  "dead_zone":0.06,
  "snap":true,
  "feedback_ms":1000,
  "indicator_color":"#E99C26",
  "indicator_opacity":0.45,
  "indicator_px":44
}
```

`page_index` is zero-based. `x` and `y` are PDF points from the bottom-left of the displayed page. Page rotation and nonzero page-box origins are normalized by the viewer. Coordinates outside the page are clamped to displayed bounds.

`expected_generation` is optional. When it is present and differs from the loaded document, TermPDF emits `stale` and leaves viewer state unchanged.

`anchor` is the vertical viewport anchor from the top, in `0..1`. `dead_zone` is the half-height of the no-scroll zone, in `0..0.5`. `snap` defaults to `true` and controls whether a nearby text glyph may become the native text cursor. These fields affect `goto` only.

### Highlight

```json
{
  "command":"highlight",
  "page_index":0,
  "x":100.0,
  "y":200.0,
  "expected_generation":"<generation>",
  "feedback_ms":1000,
  "indicator_color":"#E99C26",
  "indicator_opacity":0.45,
  "indicator_px":44
}
```

`highlight` keeps the exact requested point. It never scrolls, snaps to text, selects text, moves the native cursor, or changes the viewport. It can succeed while the point is off-screen.

## Visual options

These fields are per-request preferences for `goto` and `highlight`.

| Field | Default | Valid values |
| --- | ---: | --- |
| `feedback_ms` | `1000` | integer `0..10000`, where `0` disables the marker |
| `indicator_opacity` | `0.45` | finite number `0..1` |
| `indicator_color` | native blue | exactly `#RRGGBB`, upper or lower case |
| `indicator_px` | `44` | integer `8..64`, or the adaptive object below |

Adaptive sizing uses the current terminal cell height.

```json
{"relative_to":"cell_height","scale":2.2,"min":24,"max":64}
```

The resolved diameter is `clamp(round(scale * cell_height_px), min, max)`. `scale` must be finite and positive. `min` and `max` must be integers in `8..64`, with `min <= max`. Unknown fields and unsupported references are rejected. If cell geometry is unavailable, TermPDF uses the fixed default clamped to the requested bounds.

## Events

Common events include:

```json
{"event":"pong","schema":"termpdf.control.v1"}
{"event":"error","schema":"termpdf.control.v1","message":"unknown command"}
{"event":"stale","schema":"termpdf.control.v1","generation":"<generation>"}
{"event":"reload","schema":"termpdf.control.v1","generation":"<generation>","page_count":6}
```

A successful `goto` reports the resolved point and whether a native text cursor was found.

```json
{"event":"goto","schema":"termpdf.control.v1","ok":true,"generation":"<generation>","page_index":0,"x":100.0,"y":200.0,"text_cursor":true}
```

A successful `highlight` reports the exact point and does not emit click or cursor events.

```json
{"event":"highlight","schema":"termpdf.control.v1","ok":true,"generation":"<generation>","page_index":0,"x":100.0,"y":200.0}
```

## Input events

- `click` is emitted for a left-button press over a page in Normal mode. Page gaps and status-bar clicks produce no event.
- `cursor` is emitted when `s` is pressed in Normal mode and reports the native text cursor position.
- `reload` is emitted when watch mode replaces the loaded document.
- Click and cursor events carry `page_index`, bottom-left `x` and `y`, `page_width`, `page_height`, and `generation`.
- Input events are dropped when no client is connected.

## Error handling

Invalid JSON, unknown commands, invalid types, non-finite numbers, malformed colors, out-of-range values, stale generations, unsupported modes, and invalid page indices produce an error or stale event. Do not mutate the viewer based on a failed request. Read a fresh `state` after `stale`, then recompute coordinates if the PDF changed.

External navigation and highlighting are accepted only in Normal mode. When the viewer is in Search, Command, Outline, Follow, Set Mark, Jump Mark, Visual, or Presentation mode, the request is declined and the interaction state is preserved.
