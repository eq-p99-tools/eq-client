- Read each WLD file once. libeq's model view is now made from the parsed
  document and returns an error where it used to panic, so zones, object
  models, boats, items and character models stop parsing every file twice,
  and the zone and actor reads no longer run inside a panic guard. A world
  file whose mesh names faces or a material it does not hold is refused with
  "could not parse WLD data" and the reader's reason, where the guard used
  to report that the zone reader stopped. The EQG zone reader keeps its
  guard. Pins libeq at `a789dd63`.
