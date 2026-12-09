- `/netstats` prints the connection's round trip times as Titanium does:
  "Ping Times", then master, average, low, high, last and reliable avg in
  milliseconds, each indented by three non-breaking spaces, in the
  program's colours (0xf, 0xa), to the log as its own lines. The numbers
  come from the session's latest status (every 30 seconds in a zone) and
  are 0 until measured; nothing is sent.
- eq-network repinned to 5be8b122 (round trip times on the session's status).
