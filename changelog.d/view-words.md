- `/fontface` alone says the program's usage line (3378); with a name it
  does nothing, since the program writes the font to `eqclient.ini`, which
  this client never writes. `/viewport` alone says the view's place
  (`x 0 y 0 w <width> h <height>`, the whole window) then 15008; words that
  are not `reset` or four numbers say 15008; `reset` and four numbers don't
  shrink the view here (our windows draw through the 3D camera) and say
  nothing. `/mcicontrol` does nothing.
