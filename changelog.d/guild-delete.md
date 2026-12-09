- `/guilddelete`, as Titanium runs it (0x49c472): anyone but the guild's
  leader hears its line 9059 and nothing is asked. The leader is asked
  9060 on the confirmation dialog for 20 seconds; only Yes sends the
  disband and says 9061 at once. No, the wait running out or the session
  ending sends nothing. Scripts get the same question and answer it as a
  player does. Only the whole word works: the program's shortest form for
  it is unread.

- A Yes given on the very frame the 20-second wait runs out no longer disbands the guild.
