# Simulators over the relay: link measurements

Measured for `sim-relay` on 2026-12-29, on mac2 over an SSH connection to itself, through a ProxyCommand that shapes each direction (rate, and a fixed one-way delay). The far side was the real `shelbi relay` from the branch, in an isolated `SHELBI_HOME`. mac2 has no `idb_companion`, so no real simulator could stream: a stand-in host sent 60 pictures a second sized after the spike (6 kB a delta picture at full size, 60 kB a keyframe, scaled by scale^1.5, so half size is about 35% of the data), about 2.4 Mbit/s at full size. Real video over SSH is still unmeasured.

A probe client watched at full size, said what it had after each picture, sent an input every 100 ms, and made a request on a second relay stream every 200 ms (as a terminal keystroke would).

## Results (final pacer)

| Link | Size held | Video | Video delay p50 / p95 | Input round trip p50 / p95 | Other stream p50 / p95 |
|---|---|---|---|---|---|
| unshaped | full | 2.4 Mbit/s | 1 / 1 ms | 1 / 1 ms | 1 / 2 ms |
| 4 Mbit/s, 40 ms | full, every picture | 2.7 Mbit/s | 24 / 115 ms | 53 / 142 ms | 53 / 150 ms |
| 2 Mbit/s, 40 ms | half, then quarter | 0.7 Mbit/s | 23 / 44 ms | 46 / 120 ms | 46 / 75 ms |
| 1 Mbit/s, 80 ms | quarter | 0.35 Mbit/s | 43 / 46 ms | 86 / 226 ms | 87 / 124 ms |

The 4 Mbit/s p95s are one full-size keyframe's time on the link (60 kB is 120 ms there).

## What the measurements changed

- **Late answers are judged over 400 ms, not one at a time.** At first each late answer counted as congestion. A keyframe takes a while to cross a slow link and the pictures behind it wait, so a 4 Mbit/s link that fits full size was taken down to a quarter (0.7 Mbit/s used). Judging the shortest round trip over the last 400 ms keeps it at full size.
- **The smallest window is 8 KiB, not 32 KiB.** What is on its way is what input answers wait behind: 32 KiB is 260 ms at 1 Mbit/s. A picture bigger than the window still goes once nothing else is on its way.
- **The window grows only while it holds pictures back.** Grown while the video didn't fill it, it let a later keyframe flood a slow link: at 1 Mbit/s the other stream's p95 went from 315 ms to 124 ms with this.
- **A full window stays a reason to step down.** Without that, a 2 Mbit/s link skipped nearly half the pictures at full size instead of going coarser.

## Dropped connection

Killing the SSH client mid-stream ended the relay and the stream. The host ran on (same process, uninterrupted), and a new connection got pictures again at once. The desktop pane's own reconnect (last picture kept, `Reconnecting to mac2…`, tried every 2 s) is covered by `one_on_another_machine_reconnects_after_a_drop_without_restarting`.

## Load while measured

The first runs (the table above) were taken at about 23:10 to 23:20 on 2026-12-29 while mac2 was heavily loaded by other work (load averages around 230 to 330, four simulators, and a CrownKeep soak test at least around then).

Retaken at 01:00 on 2026-12-30 with no soak running (load average about 2, checked before each run), same pacer, same stand-in host, 30 s each:

| Link | Size held | Video delay p50 / p95 | Input round trip p50 / p95 | Other stream p50 / p95 |
|---|---|---|---|---|
| unshaped | full | 1 / 1 ms | 1 / 2 ms | 1 / 2 ms |
| 4 Mbit/s, 40 ms | full; half once, back to full within the run | 26 / 106 ms | 52 / 149 ms | 53 / 153 ms |
| 2 Mbit/s, 40 ms | half, then quarter | 26 / 62 ms | 52 / 125 ms | 52 / 134 ms |
| 1 Mbit/s, 80 ms | quarter | 45 / 51 ms | 92 / 260 ms | 92 / 134 ms |

These match the loaded runs closely, so the load didn't distort them much. At 4 Mbit/s a keyframe and the pictures queued behind it can still fill the window once, which steps down to half for a calm spell (15 s) before going back up.
