- Fix the once-a-frame wake of the zone session, which never reached its
  connection, so a request still waited for a packet or up to 50 ms. Pins
  eq-network at `fcd8cf2b`: the boxed connection now passes the wake on, and
  a session that cannot be woken says so in its diagnostics. This is where
  position updates start to leave on the frame's cadence. The pin also
  brings record reads through the bounds-checked reader for the remaining
  decoders.
