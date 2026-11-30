- Show and close the Group window with its key (Alt+P) and its Windows menu
  entry in every group state, as the official client does (eqgame.exe
  0x4619cd, key command 0x39). Pressing the key before a group formed used
  to keep the window hidden once the group came. Neither a group nor an
  invitation opens or closes the window any more: it starts open, as the
  official client builds it (0x50c35a), and stays as the player left it.
  Still open against the official client: the window's open state is not
  saved between runs, and the server's window messages that show or hide it
  are not handled.
