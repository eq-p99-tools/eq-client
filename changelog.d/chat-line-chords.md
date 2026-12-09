- Keys: while the chat line is open, Left Alt chords, Ctrl chords and the
  F-keys and Page Up/Down still run their commands (Alt+K, Ctrl+B, F1 ...),
  as Titanium's chat edit passes them on to the key map (0x5b9730). Ctrl
  with the line's own edit keys (Backspace, Delete, Enter, Home, End,
  arrows) and Ctrl+V (paste) stay the line's, a Right Alt chord is Alt Gr,
  and plain or Shift keys type. Toggle Target, Tell, Reply, the say and
  emote line keys and Reply Target do nothing while typing, as in the
  program (0x496aef). Other text fields still keep every key, and so do
  this client's hotbar bind and clear keys.
