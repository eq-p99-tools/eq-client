- Wake the zone session once a frame, after the frame's requests are queued
  (architecture review 2026-11-29, F1). The session used to look at its
  queue only when a packet arrived or 50 ms passed, so in a quiet zone a
  request, and the position the session sends on its own timers, could leave
  up to 50 ms late. This changes when position updates are sent, never what
  they hold. With no frames the session keeps its 50 ms pace. Pins eq-network
  at `94b22fa3`, which also keeps one receive buffer per connection, adds a
  "Zone loop" line to the 30-second diagnostic, and reads record fields
  through one bounds-checked reader.
