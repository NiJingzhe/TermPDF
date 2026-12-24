---
name: termpdf
description: Operate an already running TermPDF viewer through its optional Unix JSON control socket to inspect state, navigate, highlight, and react to document events.
---

# TermPDF control

How to read this skill
1. Read this file first.
2. Read [references/control-socket.md](references/control-socket.md) only when constructing requests or decoding events.

MUST rules
- MUST use a private socket directory with mode `0700`, never a shared `/tmp` socket.
- MUST call `state` first and retain its `generation` before sending navigation or highlight requests.
- MUST send zero-based `page_index` and PDF points measured from the displayed page's bottom-left corner.
- MUST include `expected_generation` when a reload may have occurred and retry from a fresh `state` after `stale`.
- MUST use `goto` for viewport navigation and `highlight` for a marker that must not move the viewport or text cursor.
- MUST inspect every response event and stop on `error` unless the request can be corrected safely.

## Purpose

Use this skill when an agent needs to show a reader a location in an open PDF, inspect the viewer state, or receive click, cursor, and reload events. The socket is disabled by default and is local to the machine. It does not provide source-code semantics or a network API.

## Start or find a viewer

If the user asks to open a PDF with external control, use a private runtime directory and start the viewer with the socket enabled.

```sh
socket_dir="${XDG_RUNTIME_DIR:-$HOME/.cache}/termpdf"
install -d -m 700 "$socket_dir"
termpdf document.pdf --watch --control-socket "$socket_dir/viewer.sock"
```

Do not take over or terminate an existing viewer unless the user asks. The socket accepts one client connection at a time. A second client receives `busy` and is closed.

## Agent workflow

1. Locate the socket path from the launch command or the user's environment.
2. Connect over `AF_UNIX` and send one newline-delimited JSON object per line.
3. Send `{"command":"state"}` before acting. Use the returned page boxes and viewport geometry to convert a requested location into PDF coordinates.
4. For source-to-PDF navigation, send `goto` with `page_index`, `x`, `y`, and `expected_generation`. Add `snap: false` when the exact point must be preserved.
5. For a visual marker that must not change reading position, send `highlight` with the same coordinates and generation.
6. Read the response event. On `stale`, call `state` again and recompute the request. On `error`, preserve the viewer state and correct the request before retrying.
7. Keep reading events while the workflow needs click, cursor, or reload notifications. Close the client connection when finished.

## Coordinate and interaction rules

- `page_index` is zero-based.
- Coordinates are PDF points from the bottom-left of the displayed page. Use `state.pages[*]` for the displayed width and height.
- `goto` may snap to a nearby text glyph, scroll toward the requested point, and move the native text cursor.
- `highlight` never snaps, scrolls, selects text, or moves the native text cursor. An off-screen highlight can be accepted without becoming visible.
- Both commands are accepted only in Normal mode. Preserve the user's active search, command, follow, visual, outline, mark, or presentation interaction.
- The document `generation` is the lowercase SHA-256 of the PDF bytes currently loaded by PDFium. Treat it as an opaque value.

## Minimal request examples

```json
{"command":"state"}
{"command":"ping"}
{"command":"goto","page_index":0,"x":100.0,"y":200.0,"expected_generation":"<generation>"}
{"command":"highlight","page_index":0,"x":100.0,"y":200.0,"expected_generation":"<generation>","feedback_ms":1000}
```

For the complete command fields, response events, visual feedback options, security constraints, and event semantics, read [references/control-socket.md](references/control-socket.md).
