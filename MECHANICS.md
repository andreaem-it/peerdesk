# PeerDesk – how it works and where each value comes from

PeerDesk is a free remote desktop with a direct peer-to-peer link: the two computers talk to each
other over one TCP connection, with no relay server in between (like AnyDesk's
"Consenti collegamenti diretti" option, setting `ad.anynet.direct`).

## Connection

| Value | Here | Source |
|---|---|---|
| Listen port for incoming direct connections | 7070, next free port up to 7079 if busy | `ad.anynet.listen_port` read in sub_10068b6cc (ev_8d3f126f…); default 7070 **estimated** (AnyDesk's documented default; on this Mac 7070 is already taken by another process, most likely AnyDesk) |
| Direct connections on/off | on | `ad.anynet.direct`, `-[ADSettingsConnectionController allowDirectPressed:]` (ev_0d0e3a54…) |
| Address shown | Public IPv4 ("Da Internet", asked once at start from api.ipify.org, which only sees the request) and LAN IPv4 ("Nella stessa rete", VPN/proxy 198.18.0.0/15 left out) | estimated: AnyDesk shows a 9-digit ID from its servers, which a serverless link can't have |
| Router port (UPnP) | Asked automatically when listening; lease 3600 s renewed every 30 min; removed on quit or port change; searched from each LAN address (a VPN/proxy can hide the router). If the router has no UPnP, or the operator shares the public address (CGNAT, private external IP), the window says so | estimated (AnyDesk relies on its relay servers instead) |
| Session code | 9 digits, new after every session and on "Nuovo" | estimated (AnyDesk IDs are 9 digits) |
| Connect timeout | 10 s | estimated |
| Time to accept an incoming request | 60 s, then refused | estimated |
| One session at a time | yes | estimated |

## Security

- The session code never travels on the wire: SPAKE2 (Ed25519) turns it into a 256-bit key, so a
  wrong code fails and nobody listening can brute-force it offline. Estimated choice: AnyDesk uses TLS
  with its own certificates (`ad.anynet.cert`, `ad.anynet.cli_ciphers`), which needs its servers.
- Every message is sealed with ChaCha20-Poly1305 and a per-direction counter nonce (replays and
  reordering fail).
- The person at the remote computer must still press **Accetto** (texts from AnyDesk's Italian
  strings: `ad.accept.btn.accept` "Accetto", `ad.accept.btn.dismiss` "Rifiuta",
  `ad.accept.auth.allow_group_title` "Consenti a:", `ad.accept.auth.screen`, `ad.accept.auth.control`,
  `ad.accept.auth.clipboard`).

## Screen

| Value | Here | Source |
|---|---|---|
| Frame interval | 50 ms (up to 20 images per second) | estimated – AnyDesk's codec and rate are unknown (unk_ecfcc2a1e044c4da) |
| Image format | The screen is cut into 128×128 squares; only squares that changed are sent, each as a JPEG at quality 88 with full colour (4:4:4) | estimated (AnyDesk uses its own codec) |
| Largest width sent | 2560 px (wider screens are halved) | estimated |
| Unchanged squares | not sent again | estimated |
| Remote picture | scaled to fit the window, aspect kept | estimated |

## Input (controls)

- Mouse: position (as a fraction of the remote screen), left/right/middle buttons pressed and
  released separately (dragging works), wheel (20 points = 1 step).
- Keyboard: typed text is sent as text; Enter, Tab, Backspace, Esc, Delete, arrows, Home/End,
  PageUp/PageDown, F1–F12 and any key with Cmd/Ctrl are sent as key presses. Cmd on a Mac and Ctrl on
  Windows/Linux both mean "the shortcut key" of the remote computer.
- Only with "Consenti uso tastiera e mouse" ticked; otherwise "solo visualizzazione".

## Clipboard

- Text only, checked every 500 ms (estimated), both ways, only with "Consenti uso Appunti". Only
  copies made during the session are shared.

## Not in this version

File transfer, chat, audio, address book, unattended password, relay/ID servers, NAT hole punching: when the router can't open the port by itself, the host needs it forwarded by hand or a VPN.
