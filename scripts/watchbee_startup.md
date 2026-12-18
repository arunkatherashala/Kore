# Start watchbee at login (manual, one shortcut)

watchbee never installs itself. To start it when you log in, add one shortcut by hand:

1. Build or copy the binary you want to run, e.g. `C:\Users\<you>\kw\live-bin\kore-self.exe`.
2. Press `Win + R`, type `shell:startup`, press Enter. The Startup folder opens.
3. Right-click in the folder -> New -> Shortcut.
4. Location: `"C:\Users\<you>\kw\live-bin\kore-self.exe" --watchbee --port 7981`
   (add `--owner <name>` if your owner is not `arun`). Next -> name it `watchbee` -> Finish.
5. Optional: right-click the shortcut -> Properties -> Run: `Minimized`.
6. Log out and in (or double-click the shortcut once). Check `%USERPROFILE%\.kore-self\watchbee.log`.

To stop it: put `watchbee = off` in `%USERPROFILE%\.kore-self\<owner>\controller.txt`; it stops the
daemon and exits within a second. Remove the line before starting it again.
To remove the autostart: delete the shortcut from the Startup folder.

Optional pin: `%USERPROFILE%\.kore-self\<owner>\brain.lock` with two lines
`binary = <full path to kore-self.exe>` and `sha256 = <hash>` (hash from
`certutil -hashfile <path> SHA256`). watchbee then refuses any binary whose hash differs.

## Since amendment 1 (docs/WATCHBEE.md): detached by default

`kore-self --watchbee` now starts a detached watchbee and the launcher exits at once, so closing
the terminal or ending the session that started it no longer stops the brain. The daemon also
watches watchbee: if watchbee dies, the daemon starts a new one within about a minute, which
adopts the running daemon instead of starting a second one. Add `--foreground` to keep watchbee
in the terminal (old behaviour). `watchbee = off` still stops everything, and nothing respawns
while it is set.

## Optional: Task Scheduler (by hand, instead of or as well as the Startup shortcut)

watchbee never creates tasks. If you want it brought back after a session restart without
logging in again, add one task yourself:

1. Start -> type `Task Scheduler` -> open it -> Action -> Create Task... (not "Basic Task").
2. General: name `watchbee`; choose "Run only when user is logged on"; leave "Run with highest
   privileges" unchecked.
3. Triggers -> New: "At log on" (your user). Optional second trigger: "On workstation unlock".
   Optional: "Repeat task every 15 minutes, for a duration of Indefinitely" — a second launch
   is harmless, it finds the running watchbee and exits 0.
4. Actions -> New: Program `C:\Users\<you>\kw\live-bin\kore-self.exe`, arguments
   `--watchbee --port 7981` (add `--owner <name>` if needed), Start in
   `C:\Users\<you>\kw\live-bin`.
5. Conditions: uncheck "Start the task only if the computer is on AC power".
6. Settings: "If the task is already running" -> "Do not start a new instance". OK.
7. Right-click the task -> Run, then check `%USERPROFILE%\.kore-self\watchbee.log` for a
   `detach` or `already_running` line.

To remove it: Task Scheduler -> select `watchbee` -> Delete.
