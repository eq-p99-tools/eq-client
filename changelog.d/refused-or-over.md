- Keep the session when the server's client generation cannot carry a
  command: the command is refused in words and the next one goes on, where
  it used to end the session. Pins eq-network at `c4d96940`, which tells a
  refused command from the end of a session throughout, reads every decoder
  and encoder with bounds checks, and returns a typed error from a run. The
  client now matches on that error for the words it shows when a session
  ends, instead of asking the error what it once was.
