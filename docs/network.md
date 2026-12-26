# Printing over the network

Amber can find resin printers on your network, show how each print is
going, send it a sliced file and start it, and pause, resume or stop it.
Everything stays on your own network: Amber talks to the printer
directly, with no account and no cloud service in between.

Open it from **Slice → Printers on the network…** or the printer button
at the right of the top bar. Once a printer is saved, the top bar shows
how it is doing ("Workshop Pi · 45 %"), and **Send** next to Export
slices if needed, writes the file the printer reads and sends it.

## Which printers

| Kind | Printers | Port | Found by a scan | Send a file | Start, pause, resume, stop | Files on it | Camera | Login |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| SDCP 3 | Newer Chitu WiFi boards, such as the Elegoo Saturn 4 Ultra, Saturn 4 Ultra 16K and Mars 5 Ultra | 3030 (WebSocket), 3000 (UDP to find it) | yes | yes | yes | list, delete | its own, where it has one, or one you set | none |
| SDCP 1 | Chitu WiFi boards of the generation before, such as the Elegoo Saturn 3 Ultra | 3000 (UDP); the printer connects back to Amber | yes | yes (the printer downloads it from Amber) | yes | no | one you set | none |
| Early Chitu WiFi | The first Chitu boards with WiFi, such as the Anycubic Photon and Photon S and the Phrozen Shuffle | 3000 (UDP) | yes | yes, in small pieces (slow: think minutes for a big file) | yes | list, delete | one you set | none |
| Anycubic WiFi | Anycubic Photon Mono X, Mono X 6K and Mono SE | 6000 (TCP) | no: add it by address | **no**: these print from their USB stick | yes | list, delete | one you set | none |
| Creality HALOT | HALOT printers with WiFi | 18188 (WebSocket) | no | no | pause, resume, stop | no | one you set | the password set on the printer |
| PrusaLink | Prusa SL1 and SL1S Speed | 80 (HTTP) | no | yes | yes | list, delete | one you set | user `maker` and the password from the printer, or an API key |
| NanoDLP | Any printer run by NanoDLP (often a Raspberry Pi) | 80 (HTTP) | no | yes, as a plate | yes | list, delete | one you set | an API token, only if you set one |

What sending a file means differs: an SDCP 3, PrusaLink or NanoDLP printer
takes the upload, an SDCP 1 printer fetches the file from a small web
server Amber runs while it sends, and an early Chitu board takes it over
UDP a piece at a time with a check on each piece.

Printers that only talk to their maker's cloud service, through the
maker's app and servers, are not covered: Amber does not use those
services.

## Adding a printer

- **Find printers** asks the network for SDCP and early Chitu boards and
  lists every one that answers. Click one to add it. A board that does
  not answer a broadcast (some routers block them) can still be added by
  address.
- **Add by address** takes an IP address or name (`192.168.1.40`,
  `printer.local`, or `192.168.1.40:8080` for a port that is not the
  usual one). **Identify** works out what kind it is: it tries SDCP, then
  PrusaLink and NanoDLP over HTTP, then Anycubic and HALOT on their own
  ports.
- **Slices for** ties the printer to one of Amber's printer profiles. When
  you send a slice made for another printer, Amber says so and offers to
  switch and slice again, so a file for the wrong screen does not print
  at the wrong size.

Give the printer a fixed address in your router (a DHCP reservation) so
it keeps the same one.

A UV exposure test or vat clean turns the screen's light on, and Amber turns
it off again: when the time is up, when you press **Turn light off**, and when
you close Amber. If Amber cannot reach the printer to do so it says so; switch
the printer off then.

On a Mac, allow Amber when macOS asks whether it may find devices on your
local network. Without that, finding printers, sending and watching all
fail. If you said no, turn Amber on under System Settings, Privacy &
Security, Local Network.

### Notes for each kind

- **SDCP 1**: the printer opens a connection back to Amber, to a port
  Amber picks for that send. If your computer has a firewall, let Amber
  through when it asks, or sends will time out.
- **Early Chitu WiFi**: these boards take one piece of the file at a time
  and check each one. A 30 MB file takes several minutes. Keep the
  printer close to the router.
- **Anycubic WiFi**: copy files to the USB stick as usual. Amber can list
  them, start one, and watch, pause and stop the print.
- **HALOT**: set a password on the printer's screen for network control
  and give Amber the same one. Amber signs each request with it, the way
  the HALOT expects.
- **PrusaLink**: on the SL1 or SL1S, look under Settings → Network →
  Login credentials for the password; the user is `maker`. An API key
  works too: leave the user empty and put the key in the password field.
- **NanoDLP**: if you turned on API tokens, give Amber one. Files go up as
  plates; NanoDLP's own plate settings apply.

## Watching a print

Each saved printer is asked how it is doing every 2 seconds while it
prints and every 5 seconds otherwise. A printer that stops answering is
marked as unreachable, and Amber keeps trying, a little less often each
time, up to every 30 seconds.

The card shows the state, the file, layer *n* of *m*, how much is done,
how long it has run and how long is left, and anything the printer says
went wrong. When a print finishes or fails, Amber's window asks for your
attention (the taskbar icon flashes or bounces) and the event is noted
under **Activity**.

## Cameras

**Camera** on a printer's card opens a window with the camera's picture,
live. Under it are the way the pictures come and their size and rate,
**Save picture**, which saves the picture shown as a PNG, and **Copy
address**, for opening the stream in a video player. Open as many as you
like, one for each printer.

- **The printer's own camera**: Elegoo's SDCP 3 printers with a camera,
  such as the Saturn 4 Ultra and Mars 5 Ultra, are asked to turn it on and
  say where it streams (RTSP, H.264, on port 554). When the window closes,
  Amber ends the stream and tells the printer.
- **A camera of your own**, for any printer: put its address in the
  printer's **Camera** field (**Change…** on the card). Amber shows:
  - RTSP cameras sending H.264: `rtsp://192.168.1.60:554/stream1`. Most IP
    cameras, and go2rtc or MediaMTX restreaming a USB camera.
  - HTTP cameras sending Motion JPEG: `http://192.168.1.61:8080/?action=stream`
    (mjpg-streamer), `http://192.168.1.61:81/stream` (ESP32-CAM).
  - HTTP addresses that give one picture each time they are asked
    (`…/snapshot.jpg`): Amber asks every second.

  Put a user name and password in the address when the camera wants them:
  `rtsp://user:password@192.168.1.60/stream1`. A camera set this way is
  used instead of the printer's own.

Things to know:

- The printers allow only a couple of viewers at a time (the printer's
  app, another slicer and Amber each count), and some keep counting a
  viewer that vanished without saying goodbye until they are restarted.
  Amber always ends its streams properly, also when it closes. If a
  printer says too many are watching while nothing else is, restart the
  printer.
- During the first layers of a print the window waits, and starts the
  camera from layer 3: printers asked to stream then can stop streaming
  until they are restarted. **Start now** starts it anyway.
- A camera that does not answer, or stops, is tried again after 5 and then
  20 seconds, then left alone until you press **Try again**, so it is not
  pestered.
- Pictures come over UDP where they can. When none come (a firewall, or a
  router between you and the camera), Amber asks for them over the RTSP
  connection instead. If your system asks whether Amber may use the
  network, allow it.
- H.265 (HEVC) cameras are not supported: set the camera to H.264. Amber
  reaches cameras over plain `rtsp://` and `http://`, not `https://`.

## Where printers are kept

Saved printers live in `printers.json` in Amber's data folder
(`~/.local/share/amber` on Linux, `%APPDATA%\Amber\data` on Windows,
`~/Library/Application Support/Amber` on macOS). It holds the passwords
and tokens you gave, as plain text, so on Linux and macOS Amber makes the
file readable by you alone; on Windows it sits in your own profile. The window and the command line share the
same file.

## From the command line

```sh
amber remote scan                       # find SDCP and early Chitu boards
amber remote add 192.168.1.40 --name "Saturn" --machine elegoo-saturn-4-ultra
amber remote add 192.168.1.50 --kind prusalink --password abc123 --name SL1S
amber remote status Saturn --watch      # follow the print until it ends
amber remote send Saturn plate.goo --print
amber remote pause Saturn               # and resume, stop
amber remote files Saturn
amber slice part.stl -o part.goo --send Saturn --print
amber remote camera Saturn                # where its camera streams
amber remote camera Saturn --picture shot.png
amber remote add 192.168.1.50 --kind prusalink --name SL1S --camera http://192.168.1.61:81/stream
```

`amber slice … --send PRINTER` slices for the printer's profile when you
have not named one with `--printer`, writes the file, sends it, and with
`--print` starts it. `amber remote --help` lists every command.

## How this was built, and what was tested

Each protocol was written from its published description or from what
open-source projects show of it:

- SDCP 3: Chitu's published specification,
  [SDCP V3.0.0](https://github.com/cbd-tech/SDCP-Smart-Device-Control-Protocol-V3.0.0).
- SDCP 1: the behaviour described by [cassini](https://github.com/vvuk/cassini)
  and [mslicer](https://github.com/connorslade/mslicer)'s remote printing.
- Early Chitu boards over UDP: the
  [Universal Photon Network Controller](https://github.com/Photonsters/Universal-Photon-Network-Controller)
  and [Octoprint-Chituboard](https://github.com/rudetrooper/Octoprint-Chituboard).
- Anycubic WiFi: [anycubic-python](https://github.com/adamoutler/anycubic-python)
  and [photoNetLib](https://github.com/SG-O/photoNetLib).
- HALOT: [Creality-Control](https://github.com/Klangen82/Creality-Control).
- PrusaLink: Prusa's [PrusaLink](https://github.com/prusa3d/Prusa-Link) OpenAPI description.
- NanoDLP: the [NanoDLP API documentation](https://github.com/nanodlp/api-docs).
- Cameras: RTSP 1.0 ([RFC 2326](https://www.rfc-editor.org/rfc/rfc2326)),
  RTP ([RFC 3550](https://www.rfc-editor.org/rfc/rfc3550)) and its H.264
  payload ([RFC 6184](https://www.rfc-editor.org/rfc/rfc6184)); how the
  SDCP 3 resin printers stream, and how they count viewers, from
  [sdcp-saturn-4-ultra](https://github.com/alfiedennen/sdcp-saturn-4-ultra).
  H.264 is decoded by the [rusty_h264](https://crates.io/crates/rusty_h264-decoder)
  crate (BSD-2-Clause), which matched FFmpeg's pictures exactly on the
  Baseline, Main and High test streams.

Amber's code is its own; only the protocols' facts came from these. Every
protocol is tested against a stand-in printer that follows the same
description: finding it, logging in, sending a file (including stopping
partway), starting, pausing, resuming and stopping, listing and deleting
files, and a printer that cannot be reached. Cameras are tested against
stand-in RTSP and HTTP cameras: over UDP and TCP, with and without a
login, losing packets, refusing, going quiet and closing. These are not
real printers or cameras.
Firmware differs between models and versions, so if your printer does
something the stand-ins do not, please open an issue with what the
**Activity** list or `amber remote status` says.
