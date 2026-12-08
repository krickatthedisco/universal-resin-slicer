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
| SDCP 3 | Newer Chitu WiFi boards, such as the Elegoo Saturn 4 Ultra, Saturn 4 Ultra 16K and Mars 5 Ultra | 3030 (WebSocket), 3000 (UDP to find it) | yes | yes | yes | list, delete | yes, where the printer has one | none |
| SDCP 1 | Chitu WiFi boards of the generation before, such as the Elegoo Saturn 3 Ultra | 3000 (UDP); the printer connects back to Amber | yes | yes (the printer downloads it from Amber) | yes | no | no | none |
| Early Chitu WiFi | The first Chitu boards with WiFi, such as the Anycubic Photon and Photon S and the Phrozen Shuffle | 3000 (UDP) | yes | yes, in small pieces (slow: think minutes for a big file) | yes | list, delete | no | none |
| Anycubic WiFi | Anycubic Photon Mono X, Mono X 6K and Mono SE | 6000 (TCP) | no: add it by address | **no**: these print from their USB stick | yes | list, delete | no | none |
| Creality HALOT | HALOT printers with WiFi | 18188 (WebSocket) | no | no | pause, resume, stop | no | no | the password set on the printer |
| PrusaLink | Prusa SL1 and SL1S Speed | 80 (HTTP) | no | yes | yes | list, delete | no | user `maker` and the password from the printer, or an API key |
| NanoDLP | Any printer run by NanoDLP (often a Raspberry Pi) | 80 (HTTP) | no | yes, as a plate | yes | list, delete | no | an API token, only if you set one |

What "Send a file" means differs: an SDCP 3, PrusaLink or NanoDLP printer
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
  usual one). **Find out** works out what kind it is: it tries SDCP, then
  PrusaLink and NanoDLP over HTTP, then Anycubic and HALOT on their own
  ports.
- **Slices for** ties the printer to one of Amber's printer profiles. When
  you send a slice made for another printer, Amber says so and offers to
  switch and slice again, so a file for the wrong screen does not print
  at the wrong size.

Give the printer a fixed address in your router (a DHCP reservation) so
it keeps the same one.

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
under **Lately**.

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

Amber's code is its own; only the protocols' facts came from these. Every
protocol is tested against a stand-in printer that follows the same
description: finding it, logging in, sending a file (including stopping
partway), starting, pausing, resuming and stopping, listing and deleting
files, and a printer that cannot be reached. These are not real printers.
Firmware differs between models and versions, so if your printer does
something the stand-ins do not, please open an issue with what the
**Lately** list or `amber remote status` says.
