# Camera models

Obscura talks Canon's EOS PTP dialect, which every EOS R body shares. What differs between bodies
lives in `crates/obscura/src/canon/models.rs`: one profile per known body, and a generic
profile for everything else.

| Body | USB id | Profile | Tested |
|---|---|---|---|
| EOS R100 | 04A9:3312 | yes | **real camera** + simulator |
| EOS R50 | 04A9:330D | yes | simulator only (`--sim-model r50`) |
| any other Canon EOS R body | — | generic | not tested |

Legend for the facts below: **[V]** verified from the cited source, **[H]** seen on real hardware,
**[A]** assumed (not confirmed; check on a real body).

## EOS R50

- USB product id 0x330D, vendor 0x04A9 **[V]** (libgphoto2 camera list, `camlibs/ptp2/library.c`).
- USB product string is the generic "Canon Digital Camera" (seen for the R100 in libgphoto2 issue
  #924) **[A for the R50]**, so the body is named by product id and by the DeviceInfo model.
- DeviceInfo: model `Canon EOS R50`, manufacturer `Canon.Inc` (no space), device version
  `3-1.2.0`, vendor extension 0x0B, capture formats JPEG, 0xB108 (CR3), 0xB10B, 0xB982
  **[V]** (gphoto2 summary in libgphoto2 issue #1019). Obscura detects the body by an exact model
  name match ("R50" is not "R50 V").
- 0xB10B is taken to be HEIF (saved as `.HIF`) **[A]**.
- Image types: RAW and C-RAW, JPEG with 2 compressions (Fine/Normal), HEIF 10-bit with 2
  compressions **[V]** (Canon UK spec sheet). HEIF is only offered with HDR PQ shooting on, and then
  instead of JPEG **[A]** (Canon manuals: HDR PQ records HEIF). Obscura never picks a non-JPEG
  quality by itself, logs "is HDR PQ shooting on?" when no JPEG is offered, and still connects.
  The HEIF image-type number in the quality property is not known **[A]**; it is shown as
  `(type N)`.
- JPEG sizes (3:2): L 6000×4000, M 3984×2656, S1 2976×1984, S2 2400×1600 **[V]** (Canon UK spec
  sheet) — identical to the R100. Size codes in the quality property: L 0, M 1, S1 0xE, S2 0xF
  **[V]** (libgphoto2 `ptp-pack.c`, ImageFormat comment), same as the R100 **[A]**.
- Default ("auto"/small) = the smallest JPEG at least ~3000 px wide (threshold 2700 px): **S1 Fine**,
  2976×1984 — the same as the R100.
- One SD card slot (UHS-I), no dual recording **[V]** (spec sheet). "Save to computer" (capture
  destination 4) as on the R100 **[A]**; if the camera refuses it, Obscura now keeps the connection
  and fetches shots from the card.
- Interface: USB-C, Hi-Speed USB 2.0 **[V]**. Wi-Fi 2.4 GHz **[V]**. Turn the camera's Wi-Fi /
  Bluetooth connection off when using USB (Canon bodies refuse USB control during a wireless
  connection) **[A]**.
- Live view: the same EVF mode (0xD1B1 = 1) and output device (0xD1B0 bit 2 = PC) as the R100,
  frames about 960×640 **[A]**; libgphoto2 issue #1131 reports live view working on the closely
  related R50 V **[V]**.
- Events: same GetEvent (0x9116); the R50 may send its property list in more than one batch, so
  Obscura now waits up to ~2 s for capture destination and live view properties (the R100 has them
  at once) **[A]**; the simulator R50 sends them a poll later to test this.
- Remote release on/off with half-press: as the R100 **[A]**. (libgphoto2 issue #1131: on the
  R50 V `--capture-image` didn't take a picture; not reported for the R50. If a real R50 doesn't
  fire, that is the first thing to look at.)

## EOS R100

- USB 04A9:3312 **[V]** (libgphoto2 list, issue #924), model `Canon EOS R100`, manufacturer
  `Canon Inc.` **[V]**. Used in production **[H]**.
- JPEG L/M/S1/S2 = 6000×4000 / 3984×2656 / 2976×1984 / 2400×1600 **[H]**; no HEIF.
- Default ("auto"/small) = S1 Fine **[H]**.

## Unknown bodies

Any other Canon camera that speaks the EOS dialect gets the generic profile: JPEG sizes not known,
small = S1, then S, M2, M, M1 (whatever the camera offers); everything else as the R100. A Canon
"EOS R…" model name is logged as "no profile for this EOS R body yet; using the generic EOS R
profile".

## TODO: other EOS R bodies

Not done (only the R100 and R50 are needed so far). USB ids already found in libgphoto2's camera list
(`camlibs/ptp2/library.c`) **[V]**, for when profiles are added:

| Body | USB id |
|---|---|
| EOS R | 04A9:32DA |
| EOS RP | 04A9:32E2 |
| EOS R5 | 04A9:32F4 |
| EOS R6 | 04A9:32F5 |
| EOS R7 | 04A9:32F7 |
| EOS R10 | 04A9:32F8 |
| EOS R3 | 04A9:32FC |
| EOS R5 C | 04A9:3303 |
| EOS R6 Mark II | 04A9:330B |
| EOS R8 | 04A9:330C |
| EOS R1 | 04A9:3313 |
| EOS R5 Mark II | 04A9:3314 |
| EOS R50 V | 04A9:3320 (already in the driver script's list) |
| EOS R6 Mark III | 04A9:3323 |
| EOS Ra | not found |

To do per body: JPEG sizes and size codes (the R5 Mark II uses JPEG compression code 0 per
libgphoto2's ImageFormat table, which the small-size pick does not consider yet), card slots and
which slot `capture destination = card` writes to, HEIF/HDR PQ behaviour, R5 C photo/video switch,
R1/R3 vertical grip shutter, `PTP_DONT_CLOSE_SESSION` for the R and RP (libgphoto2 flags), and the
EOS R's preference for 1 MB download chunks (libgphoto2 comment; Obscura already uses 1 MB).

## Sources

- libgphoto2 camera list: https://github.com/gphoto/libgphoto2/blob/master/camlibs/ptp2/library.c
  (facts only; Obscura is MIT and shares no code with it)
- libgphoto2 ImageFormat encoding: https://github.com/gphoto/libgphoto2/blob/master/camlibs/ptp2/ptp-pack.c
- libgphoto2 issue #1019 (EOS R50 summary): https://github.com/gphoto/libgphoto2/issues/1019
- libgphoto2 issue #1131 (EOS R50 V): https://github.com/gphoto/libgphoto2/issues/1131
- libgphoto2 issue #924 (EOS R100): https://github.com/gphoto/libgphoto2/issues/924
- Canon UK, EOS R50 specifications: https://www.canon.co.uk/cameras/eos-r50/specifications/
