`/mp3` now works as it does in Titanium:
- `/mp3 add <file>` adds songs to a playlist, with `*` and `?` wildcards or an `.m3u` list. Paths are relative to the game folder.
- `/mp3 play`, `play #`, `pause`, `stop`, `count`, `list`, `clear`, `clear #`, `shuffle` and `ordered` control the playlist, with Titanium's replies.
- `.mp3` and `.wav` songs play at the music volume. While the playlist plays, the zone's music is silent; combat music is unaffected.
- The Music Player window opens with Alt+K or `/mp3` alone. Its Play, Pause, Stop, Back, Next, Random, Delete and Clear buttons work. Add puts `/mp3 add ` in the chat line for you to finish.
- Not built yet: the window's song list, timer and volume slider, Save, and remembering the list between sessions.
