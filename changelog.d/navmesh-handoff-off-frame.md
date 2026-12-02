- Split, count and log a zone's navigation mesh on its background task
  instead of on the frame that takes it, and free a zone's old mesh off the
  frame too. Splitting a large zone's mesh for the three walker sizes held
  one frame for about a quarter of a second after zoning, long enough for
  the session to refuse two movement requests as stale.
