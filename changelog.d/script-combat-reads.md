- Scripts can follow a fight: `target.distance` is how far the target is and `target.moving`
  whether the server last reported it on the move, so a loop can tell a root has held.
- `seen_text("words")` and `wait_text("words", ms)` watch for a chat line, such as a spell
  landing or wearing off, that arrived since the run started or the last `forget_text()`;
  `chat.last` reads the newest line and stays private like the tell fields.
- `keep_away(range, ms)` backs away from the target while facing it.
