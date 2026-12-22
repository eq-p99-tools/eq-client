- Scripted walks (`walk`, `walk_to`, `walk_exit`) take the zone's own teleporter
  pads: they step on the pad and go on from where the player arrives. Pads come
  from the installed zone's lines and the server's zone points, with no list of
  zones, so `walk_to` reaches places such as guild halls that no walk joins.
