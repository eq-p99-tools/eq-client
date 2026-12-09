- `/safelock` works as in Titanium: `/safelock <password>` (at most 31
  characters, kept in memory only) locks, and the same password unlocks.
  While locked, the key commands that need the player able to act (Tab's
  target swap, the Actions page keys, the who, invite, disband and camp
  keys, the screenshot key, clearing the target and the combat ability
  keys) do nothing, a `;` channel line is refused, and `/quit` and `/exit`
  stay, each with the program's line. The lock ends at the next zone entry.
