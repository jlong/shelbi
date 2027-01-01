# Shelbi Remote for iPhone: the base, as built

Screenshots of the iPhone app's base (`rm-ios-shell`): machines, pairing, the connection's states and the app lock, each next to the design it follows (Plans/shelbi-remote-design.md), in dark and light.

Taken in the iOS Simulator (iPhone 17 Pro, iOS 26.3) against a test `sshd` with its own home, port and host keys, and a Shelbi home of its own with three demo projects. The too-old screen is a real Shelbi 0.18.0 relay; the removed screen follows `shelbi remote phones remove` on that test machine; the host key screen follows restarting the test `sshd` with another host key. The Tailscale SSH screens use the core's stand-in server. The waiting-for-approval screen is drawn with a Debug-only flag, because a test SSH server can't hold a sign-in open behind its banner the way Tailscale SSH does (the core's tests check that state's order).

Where a screen differs from the design: the too-old screen shows the Homebrew and APT commands the README documents, rather than an install script; the connecting banner sits on the machine's screen and over Needs You, since the Needs You list itself comes with `rm-ios-home`.

![lock: design next to build](images/01-lock.png)

![add machine: design next to build](images/02-add-machine.png)

![confirm: design next to build](images/03-confirm.png)

![enter details: design next to build](images/04-enter-details.png)

![tailscale ssh: design next to build](images/05-tailscale-ssh.png)

![tailscale confirm: design next to build](images/06-tailscale-confirm.png)

![projects: design next to build](images/07-projects.png)

![connecting: design next to build](images/08-connecting.png)

![asleep: design next to build](images/09-asleep.png)

![too old: design next to build](images/10-too-old.png)

![removed: design next to build](images/11-removed.png)

![host key: design next to build](images/12-host-key.png)

![tailscale states: design next to build](images/13-tailscale-states.png)

![machine you: design next to build](images/14-machine-you.png)
