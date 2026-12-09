- Scripts: `click window NAME` for a window the EQ menu doesn't list (such
  as the Alarm window or the map toolbar while it is closed) now ends the
  script before the menu is opened, instead of leaving the menu open after
  "click target is not visible".
- `/played` shows the real birthday, total played time and entitled time
  on Titanium servers (eq-network 0dd54376 reads the profile's fields past
  its leading checksum).
