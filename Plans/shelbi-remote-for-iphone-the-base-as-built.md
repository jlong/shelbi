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

## Round 2: the lock covers everything

After the first review the lock and the app switcher's cover moved to a window of their own above the app's, so they cover sheets, full-screen covers and dialogs too. Each picture is dark then light, from `UITests/LockTests.swift`, which starts locked (no `-ShelbiNoLock`) with the Simulator's Face ID enrolled and answers the prompt itself. The grey square on the lock is the Simulator's own Face ID prompt.

A pairing link opened while locked: the lock stays and nothing opens behind it; Add Machine opens once unlocked. (The link is an expired test code, so Add Machine says so.)

![A link opened while locked: the lock holds, then Add Machine after unlocking (dark, light)](images/15-link-while-locked.png)

The app switcher with Enter Details open and a link typed in: it shows the cover, opaque, not the sheet. (The cover was a blur before; in light mode a blur let the sheet's shapes show through, so it now has the app's canvas under it.)

![The app switcher shows the cover, not the sheet (dark, light)](images/16-app-switcher.png)

Back from the home screen with that sheet open: the lock is over it, and VoiceOver and a keyboard reach only the lock. Once unlocked the sheet is still there, but the pasted link is gone.

![The lock over the Enter Details sheet, then the sheet after unlocking with its link box empty (dark, light)](images/17-lock-over-sheet.png)

When the lock can't check: with no passcode on the phone the app opens and You says why (and the app locks again the next time it comes back once there is one); for any other reason it stays locked and says why. A Simulator always has a passcode and can't fail this check, so these two come from Debug-only flags (`-ShelbiNoPasscodeUnlessEnrolled`, `-ShelbiLockCantCheck`).

![No passcode: You says to set one. Can't check: the lock stays and says why (dark, light)](images/18-lock-checks.png)
