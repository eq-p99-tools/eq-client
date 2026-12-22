- Scripted walks (`walk`, `walk_to`, `walk_exit`) take the zone's own teleporter
  pads: they step on the pad and go on from where the player arrives. Pads come
  from the installed zone's lines and the server's zone points, with no list of
  zones, so `walk_to` reaches places such as guild halls that no walk joins.
- They ride lifts too: a walk waits beside a lift, calls it with the lift or its
  lever when it stands at the other end, rides it and steps off. Where to get on
  and off comes from the lift's own model, with no list of lifts.
- A walk waits for a lift that comes back by itself rather than using it again,
  gets off or rides on when it starts on a lift, and never steps down to where a
  lift comes to stand.
- Walks, chases and Find cross a doorway whose sill has no top, such as the
  Felwithe palace's, because a route now passes over whatever is lower than the
  program raises the player's body. They used to refuse it, and spent about four
  seconds on a slower search each time.
- A walk also waits for a lift that stands in its way and will leave by itself,
  such as the Kelethin lift it just rode down.
- Walks get off a lift from wherever on it the player stands, instead of
  standing on it until it leaves again, and step down from a part of it that
  leads nowhere, such as the wheel it hangs from.
- Walks open every kind of door that moves out of the way. Gates that rise, such
  as those of the guild halls in Neriak Commons, used to count as walls.
- `walk_exit` goes on into the zone line and is done when the server takes the
  player on. It used to end up to its range short of the line, without crossing.
  It heads for the nearest place in the line it can reach, finds the way
  sooner, and says why when there is none.
- A walk that begins in the air over the floor, as on entering some zones, is
  planned from the floor below.
- A walk may be given up to 30 minutes instead of one, for the largest zones,
  and the wait for the zone's floors and mesh no longer takes any of it. A walk
  that gets no nearer still ends within seconds.
