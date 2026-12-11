# Windows fast camera path: test plan (EOS R50 / R100)

Obscura 0.3.0 talks to the camera through Windows' own camera driver in one of two ways:

- **wpd-ptp fast**: reads sized to the data, big read blocks, photos in 8 MB pieces, tight event polling;
- **wpd classic**: the 0.2 way (1 MB reads and pieces), the fallback.

Nothing in Windows changes for either. The booth apps write Obscura's output to `obscura.log` in
their user data folder.

## 1. Which path is used

Plug in the camera, start the booth app, open `obscura.log` and look for:

```
opened Canon EOS R50 through the Windows camera driver
camera path: wpd-ptp fast (the driver passes N Canon operations through)
```

`camera path: wpd classic (...)` says why the fast way was not taken (e.g. `the driver does not list
0x9153`). Also worth noting once: `Windows camera driver: optimal transfer size N KB`.

Warnings to look for: `read of 4096 KB failed ...; using 1 MB reads from now on` and
`GetPartialObject of ... KB refused ...; downloading in 1 MB pieces`. Both are handled (the fast path
falls back by itself) but report them: they say what this driver/camera accepts.

## 2. Live view

With live view on screen for at least 30 s, the log has every 10 s:

```
live view: 24.5 fps, 31.2 ms per camera read, 140 KB frames (USB Canon EOS R50 (Windows driver, fast))
```

`/api/status` (http://127.0.0.1:5513/api/status) shows the same as `live_view_fps` and `live_view_read_ms`.
Note fps and ms per read for the same scene (frames of a busy scene are bigger), at least 3 readings.

## 3. Capture

Take 5 photos (S1, the default size). Each one logs:

```
capture timing: prepare 12 ms, release 310 ms, wait for photo 420 ms, second file 0 ms, download 2900 KB in 160 ms (17.7 MB/s), total 905 ms
```

Note `wait for photo`, `download` (ms and MB/s) and `total`; also try one with photo size `large`.

## 4. The old path, for comparing

Quit the booth app (Obscura with it), then set the switch for the user and start the app again:

```
setx OBSCURA_WPD_PTP 0
```

(A new login, or starting the app from a new window, picks it up.) The log must now say
`camera path: wpd classic (OBSCURA_WPD_PTP=0)`. Repeat steps 2 and 3 with the same scene and settings.
Then put the fast path back:

```
reg delete HKCU\Environment /v OBSCURA_WPD_PTP /f
```

Compare: live view fps and ms per read, capture `wait for photo`, `download` and `total`.
Expected: the fast path at least as fast everywhere; the clearest gains in `download` and `wait for photo`.

## 5. Report back

The `camera path` line, the optimal transfer size line, any warning from step 1, and the live view
and capture numbers for both paths (R50 and R100 if both are at hand).
