- Characters blend from one animation into the next instead of snapping to
  it, as the official client does: the new clip fades in over the old one
  in a straight line while the old one keeps playing, over 100 ms, or
  175 ms into standing (Titanium eqgame.exe 0x485eb7 and its table at
  0x692530; EQGraphicsDX9.dll 0x1003ac60). A change during a fade drops the
  older clip at once and fades the newer one out from where it had got to.
  Drawing only: which clip plays, and when, is unchanged. A character's
  first pose is drawn whole.
