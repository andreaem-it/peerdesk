# PeerDesk

A free remote desktop with a direct, encrypted link between two computers (no servers).

## Use

1. On the computer to control, open PeerDesk: it shows **Il tuo indirizzo** and a **Codice di sessione**.
2. On the other computer, type that address and code in the top bar and press **Connetti**.
3. The first computer shows a request: tick what to allow and press **Accetto**.

Same network: works as is. Over the Internet: use the address under "Da Internet". PeerDesk asks the
home router to open its port by itself (UPnP) and says whether it worked; if not, forward the port by
hand or put both computers on the same VPN.

On macOS the controlled computer must allow PeerDesk in System Settings › Privacy & Security under
**Screen Recording** (to send the screen) and **Accessibility** (to receive mouse and keyboard).

## Build and run

    cargo build --release
    ./target/release/peerdesk
    ./target/release/peerdesk --screenshot shots/now.png   # saves the window after ~120 frames
    ./target/release/peerdesk --self-test shots/test.json  # connects to itself and checks the loop
    cargo test

See MECHANICS.md for every value and where it came from.

## Distribute (macOS)

    ./package-macos.sh      # → dist/PeerDesk-macOS.zip (Apple silicon + Intel, ad-hoc signed)

The app has no Apple developer signature: on first launch, right-click PeerDesk › Apri › Apri.
Then allow Screen Recording and Accessibility for PeerDesk on the computer to be controlled.
