# Obscura

![digiCamControl compatible](https://img.shields.io/badge/digiCamControl-compatible-ff7a3d) ![Canon EOS R100 | R50](https://img.shields.io/badge/Canon-EOS%20R100%20%7C%20R50-cc0000) ![License: MIT](https://img.shields.io/badge/license-MIT-blue)

Open-source camera control for Canon EOS cameras — built for the **EOS R100** and **EOS R50** — over **USB or Wi-Fi**, without Canon's EDSDK.

**digiCamControl compatible:** Obscura serves digiCamControl's web server API on the same port (5513), so photobooths and other apps built for digiCamControl work with it unchanged — just quit digiCamControl and start Obscura. Unlike digiCamControl, it runs on Windows, macOS and Linux.

- **Real shutter**: presses the camera's shutter button (half-press autofocus, then full press), not a live-view grab.
- **Full resolution**: photos go straight from the camera's memory to the computer as JPEGs: S1 (2976×1984) by default for the booth, or full size (6000×4000 on the R100 and R50).
- **Every setting**: ISO, shutter, aperture, exposure compensation, white balance, color temperature, picture style, image quality, focus mode, AF method, drive, metering, Auto Lighting Optimizer, color space, aspect ratio and more — plus any other property the camera reports, by number.
- **Live view**: ~30 fps MJPEG stream or single JPEGs.
- **digiCamControl-compatible API** on port 5513, so apps written for digiCamControl (like the photobooth) work without changes.
- **Status window** showing whether the service and camera are working, with live view, a test-shot button, all settings and a log.
- No drivers to install on Windows: it talks through the camera driver Windows already uses.

MIT licensed.

## Supported cameras

| Camera | USB id | Status |
|---|---|---|
| Canon EOS R100 | 04A9:3312 | tested on the real camera |
| Canon EOS R50 | 04A9:330D | profile from Canon's specs and libgphoto2's camera data; tested in the simulator only |
| other Canon EOS R bodies | | generic profile (same protocol), not tested |

Details, sources and what is assumed per body: [docs/models.md](docs/models.md). On the R50 turn
**HDR PQ shooting off** (with it on the camera makes HEIF instead of JPEG). On any body, turn the
camera's Wi-Fi/Bluetooth connection off when using USB.

## Pieces

| | |
|---|---|
| `crates/obscura` | The library (Rust). PTP over USB, PTP/IP over Wi-Fi, Windows camera driver transport, Canon EOS protocol, camera profiles, simulated R100/R50. |
| `crates/obscurad` | The service app: HTTP API + status window. |

## Running it

Download `obscurad` for your system from Releases (or `cargo build --release -p obscurad`), plug the camera in by USB, switch it on, and run it. The window shows a green **READY** light when the camera is connected and the HTTP API is up.

```
obscurad                 window + API
obscurad --headless      API only, no window (background service)
obscurad --sim           simulated camera, for testing without hardware
obscurad --sim --sim-model r50   simulated R50 (also r50-hdr: an R50 with HDR PQ on)
obscurad --wifi 192.168.1.50
obscurad --list          list cameras
obscurad --shoot a.jpg   take one photo and exit
```

Settings live in `config.json` (Windows `%APPDATA%\obscura`, macOS `~/Library/Application Support/obscura`, Linux `~/.config/obscura`) and can be changed in the window.

### Windows
Nothing to install. Close EOS Utility, digiCamControl and the Photos import dialog first; only one program can control the camera. If you previously switched the camera to WinUSB with Zadig, that works too.

### macOS
macOS starts its own camera daemon when a camera is plugged in; Obscura stops it automatically. Quit Image Capture, Photos and EOS Utility.

### Linux
Install `packaging/60-obscura-canon.rules` to `/etc/udev/rules.d/` so you don't need root. Obscura takes the camera over from gvfs/gphoto automatically.

### Wi-Fi (experimental)
On the R100: **Wireless features → Wi-Fi/Bluetooth connection → Remote control (EOS Utility)**, join the same network as the computer, and note the camera's IP address. Put the IP in the window (Connection → Wi-Fi) or run `obscurad --wifi <ip>`. The first time, confirm the pairing on the camera. USB is faster and more reliable for a booth.

## Faster live view on Windows (WinUSB)

Out of the box Windows hands the camera to its own camera driver (WPD), and Obscura talks to it through
that. It works, but every live view frame goes through several driver round trips, so live view lags.
With the WinUSB driver Obscura talks to the camera directly.

`packaging/windows/camera-driver.ps1` does the swap and sets it up to keep working:

- `camera-driver.ps1 setup`, run once as administrator (the photobooth's Booth Setup does this on install
  and update): copies itself and `wdi-simple.exe` to `%ProgramData%\ObscuraDriver`, registers the
  **Obscura camera driver** scheduled task (runs as SYSTEM, any user may start it) and switches a
  plugged-in camera.
- Obscura starts that task by itself whenever it finds the camera on Windows' driver (plugged in later,
  other USB port, after a Windows update).
- If Obscura can't open the camera on WinUSB for a minute and a half, it asks the task to give the
  camera back to Windows' driver and stops asking for WinUSB on that PC
  (`%ProgramData%\ObscuraDriver\request\keep-windows-driver.txt`; delete it to try again).
- `camera-driver.ps1 install` (as administrator, by hand, e.g. from the photobooth's staff menu) does
  what Zadig does for the camera and also sets the task up again; it reports the outcome in
  `%ProgramData%\ObscuraDriver\last-result.json` (with `-RunId`).
- `camera-driver.ps1 restore -Keep` (as administrator) gives the camera back to Windows' driver by hand
  (also a WinUSB/libusbK driver Zadig installed for it) and keeps it there; `allow` lets WinUSB be tried
  again. `status` (any user) prints what the camera and the setup look like, as JSON.
  Set `"usb_driver": "windows"` in Obscura's config to never swap.

After the swap, Windows Photos, EOS Utility and EOS Webcam Utility no longer see the camera.
`wdi-simple.exe` is libwdi's command line tool (LGPL-3.0, github.com/pbatard/libwdi), built with
`build-wdi-simple.sh` and `libwdi-no-coinstallers.patch` (Windows' built-in WinUSB, no Windows 7 files).
The status shows `live_view_read_ms`: how long one live view frame takes to come off the camera link.

## Photobooth

The photobooth's "Canon via digiCamControl" mode works as-is:

1. Quit digiCamControl (both use port 5513).
2. Start `obscurad` (add it to startup on the booth PC).
3. In the booth/staff panel keep camera type **Canon via digiCamControl** and live view **digiCamControl (USB)**; `digiCamControlUrl` stays `http://localhost:5513`.

Captures, the live view, the panel's ISO / shutter / aperture / white balance / EV controls and the camera report all go through Obscura. Photos are also saved in the photos folder (kept 14 days by default).

## HTTP API

Default address `http://127.0.0.1:5513` (set `bind` to `0.0.0.0` to allow other machines). CORS is open.

### Native

| Method | Path | |
|---|---|---|
| GET | `/` | Status page (live view, test shot, settings) |
| GET | `/api/status` | Service and camera state, battery, shots left, all settings |
| POST | `/api/capture` | Press the shutter; returns the full-size JPEG (`X-Photo-Name/Width/Height` headers). `?format=json` returns info + `/image/<name>` URL instead. `?timeout=<s>` (5-120, default 30): a capture still waiting for the camera after that is dropped, not shot later; one already under way is waited for (up to 30 s more). Errors (`{"ok":false,"error":…}`): 503 no camera (unplugged, off, battery, lost), 409 camera busy, 504 no answer in time, 502 the camera did not take the picture (focus, lens cap, card) |
| GET | `/api/last` | Last photo |
| GET | `/api/liveview.mjpg` | MJPEG live view stream (use as an `<img src>`) |
| GET | `/api/liveview.jpg` | One live view frame |
| GET | `/api/settings` | All settings: `key`, `name`, `value`, `options`, `writable` |
| PUT | `/api/settings/{key}` | `{"value":"1/125"}` |
| PUT | `/api/settings` | Several at once: `{"iso":"400","aperture":"5.6"}` |
| POST | `/api/autofocus` | Half-press autofocus |
| POST | `/api/reconnect` | Drop and reconnect the camera |
| GET/PUT | `/api/options` | `{"photo_size":"small"}`: the JPEG the camera makes, now and on every connect — `small` (S1, about 3000 px; default, also `auto` or a long side up to 3000), `large` (largest Fine JPEG; also `full`; a RAW + L Fine set on the camera stays), `camera` (leave it). Also `--photo-size` at start |

Values are written the way the camera shows them (`"400"`, `"1/125"`, `"5.6"`, `"+1/3"`, `"Daylight"`, `"L Fine JPEG"`). Close enough also works: `"f/5.6"`, `"ISO 400"`, `"1/125s"`, `"-0.7"`, or a raw value like `"0x58"`.

Setting keys: `mode` (read-only, follows the mode dial), `iso`, `shutter`, `aperture`, `ev`, `metering`, `aeb`, `alo`, `quality`, `whitebalance`, `colortemp`, `wbshift_ab`, `wbshift_gm`, `picturestyle`, `colorspace`, `aspect`, `highisonr`, `focusmode`, `afmethod`, `drive`, `capturetarget`, `autopoweroff`, `review`, `owner`, `artist`, `copyright`, `evfoutput`, `evfmode`, plus read-only `battery`, `shotsleft`, `lens`, `serial`, `shuttercount`. Unknown properties appear as `0xd1xx`.

Shutter, aperture and ISO can only be changed in modes that allow it — put the mode dial on **M** for a booth.

### digiCamControl compatible

Point any digiCamControl client at `http://localhost:5513` (the same address digiCamControl's web server uses). Supported:

| Request | Does |
|---|---|
| `/?CMD=Capture` | Press the shutter (returns at once, like digiCamControl) |
| `/?slc=get&param1=lastcaptured` | File name of the newest photo (`-` if none) |
| `/image/<name>` | Download that photo, full size |
| `/liveview.jpg` | Current live view frame |
| `/?slc=get&param1=<property>` | Current value of a setting |
| `/?slc=list&param1=<property>` | Values the camera accepts (JSON array) |
| `/?slc=set&param1=<property>&param2=<value>` | Change a setting (`OK` or `error: …`) |

Property names: `camera.isonumber`, `camera.shutterspeed`, `camera.fnumber`, `camera.whitebalance`, `camera.exposurecompensation`, `camera.mode`, `camera.compressionsetting`, `camera.focusmode`, `camera.drivemode`, `camera.meteringmode` — or any Obscura setting key.

Full list: `/?CMD=Capture`, `/?slc=get&param1=lastcaptured`, `/?slc=get|list|set&param1=camera.isonumber|camera.shutterspeed|camera.fnumber|camera.whitebalance|camera.exposurecompensation&param2=…`, `/image/<name>`, `/liveview.jpg`.

## Library

```rust
use obscura::{Camera, Options};

let mut cam = Camera::open_usb(None, Options::default())?;   // or open_wifi("192.168.1.50", …), open_sim(…)
cam.set("iso", "400")?;
cam.set("shutter", "1/125")?;
for s in cam.settings() {
    println!("{} = {} {:?}", s.name, s.value, s.options);
}
if let Some(jpeg) = cam.live_view_frame()? { /* ~960x640 JPEG */ }
let photo = cam.capture()?;                                   // real shutter
std::fs::write(&photo.name, &photo.data)?;
cam.close()?;
```

`Options`: `save_to` (`Computer` — fastest, nothing written to the card — or `Card`), `shoot_on_af_fail` (take the picture even if autofocus can't lock; default on), `best_quality` (set the image quality on connect; default on), `photo_size` (`Small` — S1 JPEG, about 3000 px, the default — `Large` — largest Fine JPEG; a RAW + L Fine set on the camera is kept — or `Camera` — leave it alone), `keep_camera_screen`.

## Status

The protocol code is tested end-to-end against the built-in simulated R100 and R50 (side by side: connect, photo size, live view, capture to computer and card, events, the R50's HDR PQ mode) over every transport path (USB framing is shared with PTP, Wi-Fi framing has its own test with a fake camera). Only the R100 has been run on real hardware; the R50 profile is simulated. If something misbehaves, run with `-v` and open an issue with the log (the log names the camera profile used).

## Credits

Canon's PTP extensions are undocumented. The opcode, event and property knowledge here comes from years of public reverse engineering by the [libgphoto2](https://github.com/gphoto/libgphoto2) project; Obscura is a separate implementation.
