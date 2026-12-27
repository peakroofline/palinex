# Benchmark hooks of the Rune app

The program `palinex` measures itself when these variables are set. Without them nothing below runs: no clock, no file, no
extra callback. The code is in `app/src/bench.rs`.

| Variable | Meaning |
| --- | --- |
| `PALINEX_BENCH=<file>` | Append one JSON object per line to this file. Lines are written at once, so the file is complete also when the process is killed |
| `PALINEX_BENCH_STEPS=<json file>` | Also run these steps, starting after `first_data`, and record every frame. Needs `PALINEX_BENCH` |
| `PALINEX_BENCH_STEPS=-` | Read steps from standard input instead, one JSON object per line, at any time. For a harness that sends real mouse and key events and only needs `rect`, `frames` and `info`. The app keeps running when the input ends |

For a fair start also set `PALINEX_DB_PATH` to a copy of `seed.db`, `HOME` to `bench/data/home`, and pass `--no-scan` unless the scan
is part of the test. Preferences (theme, glass, sidebar) are in `rune-app.json` next to the database; write that file
before the start to choose glass on or off: `{"glass": false}`. Missing fields take their defaults.
The window's size and place are in `app.json` next to it, as in the original.

## Lines

Every line has `ms`, the milliseconds since the process started (monotonic; it includes the time before `main`). Every mark
also has `unix_ms`, the wall clock, and on Linux `t`, the nanoseconds of `CLOCK_MONOTONIC` (`time.monotonic_ns()` in Python), to compare
with the clock of the script that started the process.

The first frame is followed by one `info` line (see `info` below), so a report can say what ran.

```json
{"mark":"main","ms":3.1,"unix_ms":1790000000000.1,"t":81234567890123}
{"mark":"window_shown","ms":61.0}
{"mark":"first_frame","ms":74.2}
{"mark":"engine_ready","ms":88.9}
{"mark":"first_data","ms":131.5}
{"mark":"page_ready","page":"home","ms":131.5}
{"mark":"page_ready","page":"trends","ms":2210.4,"since_go_ms":48.3}
```

| Mark | When |
| --- | --- |
| `main` | The first line of `main` |
| `window_shown` | The native window exists and is mapped |
| `first_frame` | The first frame is presented: shell and skeletons |
| `engine_ready` | The database is open and the API answers |
| `first_data` | The first frame with real data on Home is presented. This is the "first useful picture" |
| `page_ready` | A frame of the page is presented in which no request that the page asked for is running. For `session` the first events are on the screen. `since_go_ms` counts from the click or step |

`page` is one of `home`, `work`, `project`, `session`, `trends`, `compare`, `doctor`, `settings`.

"Presented" means: the call that hands the frame to the display server returned. On X11 the real moment on the screen is
not known to any program.

## Frames

With a steps file always; with `-` between `frames` on and off. One line for each drawn frame, also the frames between steps:

```json
{"frame":412,"step":3,"ms":3120.7,"cpu_ms":2.9,"build_ms":1.8,"draw_ms":1.1,"gap_ms":16.7,"input_ms":7.4}
```

| Field | Meaning |
| --- | --- |
| `step` | Index of the step that was running, from 0 |
| `ms` | When the frame was presented |
| `cpu_ms` | Work on the UI thread for this frame: `build_ms` + `draw_ms` |
| `build_ms` | Events, view, layout and paint list |
| `draw_ms` | Upload, draw and submit. With software rendering on the CPU this holds the pixels too |
| `gap_ms` | Time since the frame before it was presented. **Only meaningful while something moves**; after a rest it is the length of the rest. Take the frames of a `scroll` step, without its first |
| `input_ms` | From the step's action (or a typed letter) to the end of the first frame after it. Only on that frame |

Compute a frame rate only from steps in which something moves without a pause.

## Steps

A JSON list. A step starts when the one before it is done.

```json
[
  {"do": "wait", "ms": 500},
  {"do": "go", "to": "#/activity"},
  {"do": "scroll", "by": 3000, "ms": 1500},
  {"do": "scroll", "by": -3000, "ms": 1500},
  {"do": "go", "to": "#/home"},
  {"do": "search", "text": "client", "every_ms": 90},
  {"do": "close_search"},
  {"do": "mark", "name": "hidden"},
  {"do": "hide"},
  {"do": "wait", "ms": 60000},
  {"do": "show"},
  {"do": "quit"}
]
```

| Step | Does | Done when |
| --- | --- | --- |
| `go` | Opens a route, as a click in the sidebar does. `to` is a dashboard address (`#/home`, `#/work`, `#/work?id=1`, `#/sessions/<id>`, `#/activity`, `#/experiments`, `#/doctor`, `#/settings`) | `page_ready`, plus `settle_ms` (default 400) so that the page transition can end |
| `period` | On Trends and Home: the period picker. `to` is `24h`, `7d`, `30d`, `90d`, `365d` or `all`, the values of the original buttons | as `go`; writes `page_ready` with `since_go_ms` |
| `scroll` | Moves the main scroll area of the page (on a session: the transcript) by `by` points at an even speed for `ms` milliseconds, one move per frame, like a touchpad | the time is over |
| `search` | Opens the palette and types `text`, one letter every `every_ms` (default 90) | the answer for the whole text is on screen |
| `close_search` | Escape | 400 ms |
| `sidebar` | Opens or closes the sidebar | 600 ms |
| `theme` | `to`: `light` or `dark` | 400 ms |
| `hide`, `show` | Closes the window to the tray; shows it again | the window is gone; the next frame is presented |
| `wait` | Nothing, for `ms` | the time is over |
| `frames` | `on`: true or false. Starts or stops the lines for each frame | at once |
| `rect` | Writes where something is, in pixels of the window: `{"mark":"rect","of":"nav:trends","x":8,"y":201,"w":191,"h":30}`, or `"missing":true` | at once |
| `info` | Writes `{"mark":"info","version":..,"renderer":"cpu"/"gpu","adapter":..,"glass":true,"profile":"debug"/"release","width":1280,"height":820,"scale":1.0}` | at once |
| `mark` | Writes `{"mark":"name", "name": ..}`, to line up with measurements from outside | at once |
| `quit` | Ends the process, exit code 0 | |

Around each step: `{"mark":"step_start","step":1,"do":"go"}` and `{"mark":"step_end","step":1,"do":"go"}`. A step may carry an `id`; every line that it causes repeats it. A `go` or `search` that gets no
answer within 20 seconds writes `{"mark":"step_timeout",..}` and goes on.

`of` in `rect` is the key of an element. The shell has `nav:home`, `nav:work`, `nav:search`, `nav:compare`, `nav:doctor`, `nav:trends`, `nav:settings`,
`palette-input`, `rescan`, `main-scroll` (the scroll area of the page, whatever its own key is). Any key that a page sets works too,
for example `range` for the period picker. The first match in the tree counts.

`PALINEX_BENCH_LIMIT` is the number of seconds that a step may take (20 without it). A `step_timeout` line has `waits_for`: the types of the requests that still ran, without ids and parameters. A page is ready only when no request runs at all, also none that an earlier page started, so one slow report can hold up every page after it. The computer test therefore makes all reports in its warm-up.

A covered or minimized window draws nothing. A page that is complete but undrawn gets `page_ready` with `"drawn": false`; its time means nothing. A timeout line also has `visible` and `last_drawn_ms_ago`. `PALINEX_BENCH_TOP` keeps the window on top on Windows.
