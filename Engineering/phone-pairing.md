# Phone pairing

How a phone pairs with a machine, is listed, and is removed: **Settings ▸ Phones** (TUI and desktop), `shelbi remote pair`, `shelbi remote phones` and `shelbi remote phones remove <name>`. The plan is [Shelbi Remote](../Plans/shelbi-remote.md); the messages the relay then offers are in [Shelbi Remote API](shelbi-remote-api.md).

## Where it lives

- `shelbi-remote-api::pairing`: the code (`PairingCode`, a URL) and the two messages the pairing command reads and answers (`PairRequest`, `PairAnswer`). Types only, so the phone reads the same ones.
- `shelbi-app::phones`: the store, the `authorized_keys` edits, the one-time key, finding how the phone reaches the machine (`reach.rs`) and the QR code. Both clients and the CLI use it.
- `shelbi-app::settings::phones`: the Settings page's model. The TUI (`shell/settings/phones.rs`) and the desktop (`views/settings_phones.rs`) draw it and run its `PhonesWork` off the UI thread.
- `shelbi-cli`'s `remote_phones.rs`: `shelbi remote pair`, `phones`, the hidden `pair-accept`, and the relay's guard.

## The code

```
shelbi-remote://pair?v=1&m=devbox&u=you&p=22&a=devbox.tail1234.ts.net&a=192.168.1.20
  &h=ssh-ed25519:<sha256, base64url>&k=<ed25519 seed, base64url>&x=<expires, unix>
```

- One-letter names, one host key (the best of ed25519, ecdsa, rsa) and `:` left unescaped keep the QR at about 49 modules, which fits an 80 by 24 terminal.
- `a` is repeated: the Tailscale name and address when there are any, then the LAN IPv4, then the host name (`.local` on a Mac).
- `k` is the one-time key's 32-byte ed25519 seed. The phone rebuilds the key from it (the public half is derived from the seed).
- With Tailscale SSH, `t=1` replaces `k`: Tailscale SSH doesn't read `authorized_keys`, so the phone gets the address and the tailnet's host key (`sshHostKeys`) and nothing is written.
- `x` is when it expires, 10 minutes after it is shown.

## The lines Shelbi writes

The one-time key, while its code is shown:

```
restrict,expiry-time="202701011210",command="shelbi remote pair-accept 3f9a…" ssh-ed25519 AAAA… shelbi-pairing
```

The phone's key, once it paired:

```
restrict,command="shelbi relay --device johns-iphone" ecdsa-sha2-nistp256 AAAA… shelbi-phone:johns-iphone
```

- `restrict` turns off port, agent and X11 forwarding and the PTY. `command=` runs that command whatever the client asks for.
- `expiry-time` is local time (OpenSSH before 8.6 has no `Z`), rounded up to the minute. sshd refuses the key after it, even if Shelbi never ran again to take the line out.
- The command runs the CLI's absolute path. When the Shelbi home isn't `~/.shelbi`, it starts with `/usr/bin/env 'SHELBI_ROOT=<home>'`. Arguments are shell-quoted, because sshd runs it through the user's shell.
- Lines are matched by their key, so a line someone edited by hand is still found.
- Every other line is kept byte for byte, in order, with its line endings. The file is written beside itself and renamed over, keeping its mode (a new file is 0600 in a 0700 `~/.ssh`). A symlinked file is followed.
- Shelbi writes only when asked (Add Phone, a remove, a code's cancel), and shows the line it wrote.

## Pairing

1. Add Phone (or `shelbi remote pair`) finds the machine's reach, makes a one-time key with `ssh-keygen`, adds its line, and shows the code.
2. The phone signs in with the one-time key. sshd runs `shelbi remote pair-accept <id>`, which reads one JSON line (`{"name": "John's iPhone", "key": "ecdsa-sha2-nistp256 AAAA…"}`) and answers one (`{"ok": true, "device": "johns-iphone", "user": "you", …}`).
3. `pair-accept` adds the phone's line, removes the one-time line, and marks the code used. A second use, a late one, or one for a cancelled code is refused with a line saying to show a new code.
4. The page (or the CLI) sees the code used, and shows the phone's line.

Cancel (or Ctrl+C in `shelbi remote pair`) takes the one-time line out at once. An expired code's line is taken out the next time any pairing work runs; until then sshd's `expiry-time` refuses it.

## Removing a phone

`shelbi remote phones remove <name>` or **Remove** deletes the phone's record, then its line. A relay started with `--device` refuses to start for a phone that isn't paired, and watches the store every 500 ms while it runs: when its phone goes, it exits, which ends the connection. The sshd test measures under 3 s from the remove to the closed connection.

## The store

Under the Shelbi home, in `phones/`:

- `paired.json`: the phones (id, name, key, fingerprint, when paired, the file and line).
- `pairings/<id>.json`: each code and its state (waiting, paired, cancelled, expired).
- `used/<device>`: when each phone last connected (the relay writes it).
- `.lock`: one flock for every change.

## Reaching the machine

- Host keys come from `ssh-keyscan -p <port> 127.0.0.1`. When it finds nothing, sshd isn't running. On a Mac that means Remote Login is off: the page says so and links to **System Settings ▸ General ▸ Sharing**. Shelbi never turns it on.
- Tailscale SSH is noticed from the tailnet status (`offers_ssh`). `--no-tailscale` (hidden, for tests) skips it.

## Tests

- `shelbi-app`: the store against a temporary home and a temporary `authorized_keys` (a code works once, expires and is refused after; other lines, their order and mode are kept; a removed phone's watch ends).
- `shelbi-cli/tests/remote_pairing_sshd.rs`, with `SHELBI_TEST_REAL_SSHD=1`: a real sshd on a free port with its own host key, `authorized_keys` and Shelbi home. It pairs with the one-time key, checks the key is refused after, that the phone's key can't run `echo`, get a PTY or forward a port, and that a remove ends its open connection at once and puts the file back as it was.
- Tests never touch the user's `~/.ssh`: both clients' pages refuse their work under `cfg(test)`.
