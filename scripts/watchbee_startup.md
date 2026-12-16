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
