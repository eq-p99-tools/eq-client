- Read the real clock in one place in the client's own systems: a system
  takes a clock parameter and hands the time on to what it calls, so a test
  can set the time instead of sleeping. Nothing changes in play. Pins
  eq-network at `19c39ce0`, whose session features take the time of the step
  they run in the same way.
