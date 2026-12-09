- The Music Player's Add and Save open the skin's file window
  (`FileSelectionWnd`), as Titanium does: it browses from the drives down,
  folders as `[name]` then files, no filter; a double click goes into a
  folder or accepts a file, Up and the folder box go back up, Ctrl chooses
  several files when adding (the box then says "Multiple Files Selected"),
  and OK or Enter accepts a typed name in the folder shown (a whole path
  when it has `:`). Save writes the list as `<name>.m3u` (any extension
  replaced): `#EXTM3U`, then `#EXTINF:-1,<title>` and the path for each
  song, CR LF line ends, overwriting silently and writing nothing for an
  empty list. While the window is open the player's buttons do nothing, and
  closing it any way cancels. Add no longer prefills `/mp3 add ` in the
  chat line.
