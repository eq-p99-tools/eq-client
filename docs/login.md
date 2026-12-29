# Logging in

[Documentation index](README.md)

## Choose an installation

Use Titanium with P99 or EQEmu, and a TAKP installation with Quarm or TAKP.
The installation supplies terrain, models, UI, strings and spell data. Titanium
servers' requested integrity files are measured when requested, after login-server
selection. On every server, P99 included, a requested file whose size and
modification time match the cache is answered from it; any other requested file is
read in full. The cache cannot see an edit that keeps a file's size and restores its
modification time; such a file is answered from the cache until the server refuses
it. A refusal clears the refused files from the cache, so the next login rereads
them. To clear the cache by hand, delete `asset-checksums-v1.json` from this
client's settings directory (see [settings](settings.md)); the next check rereads
every file it asks for. Quarm does not use the Titanium integrity path. Keep the
installation patched for the server you use.

```console
cargo run -p eq-client --release --locked -- --eq-dir "/path/to/EverQuest"
```

Players don't need the option: they [start the client](playing.md) in their
EverQuest folder. The client uses the first of these:

1. the folder in `--eq-dir`, or in `EQ_CLIENT_DIR`;
2. the folder it starts in, if that holds an installation;
3. the installation saved for the starting preset.

If there is none, it says so and ends. `--online` passes over a start folder that
clearly holds the other client than its preset needs.

One process uses one installation. A run that uses the folder it started in plays
every preset of that folder's client there. Any other preset that has a saved
installation of its own relaunches the client with that directory.

## Login, world and character selection

On Titanium servers, the client waits up to three minutes without a reply
at character selection. Missing a single connection check used to be enough
to disconnect you from a quiet server. The time limits for the login steps
are unchanged.

Normal launch opens the login screen. Choose a preset, enter account and
password, and press Connect or Enter. Tab moves between fields. Choose a world
from the login server's list, then a character and Enter World. Up/Down and Enter
also navigate the lists. No preconfigured character name is required.

Click the account or password box and press **Ctrl+V** (**Command+V** on macOS)
to paste. This appends the first line of text, up to 64 characters in the box.
Spaces count, and the password stays masked. Press **Enter** to connect.
If you type quickly or use a password manager, **Tab** changes boxes in the
order you press it. The form submits only the text entered before **Enter**.

Shortcuts such as **Ctrl+B** no longer type letters into either box.
You can type with **Shift**, **AltGr** or, on macOS, **Option**.

On Windows an ordinary login starts drawing the lake and gold logo while
the client checks the installation and starts the graphics device. A
temporary picture covers the game window while it starts drawing. The
client compares colours in the game's own rendered image with the picture
before handing over. It never reads the desktop or saves the image.

The game opens under the picture. On a maximized start, the picture covers
the desktop work area while Windows sets the size for **Restore**. The
picture follows the game window as soon as it is maximized.

Once the game has been in front, switching to another program dismisses
the picture. Minimizing the game also dismisses it. The picture cannot
take clicks and closes after 15 seconds even if the game is still starting.
Screenshots, scripts, benchmarks and agents skip it.

With `--online` the session starts under the painting, which gives way to the
first choice you still need to make. Escape cancels the login. If the server
refuses it, the login screen shows the reason and waits for you to try again.
After 15 seconds the login screen opens over the still lake and says that the
login is still under way.

The **Marginal Advantage** painting stays centred for at least one second
of rendered frames before the live scene can fade in behind the login form.
On Windows the time under the temporary picture does not count toward
either the fade or the slide.
If the scene fails to load or the server list arrives early, the logo stays
centred for two seconds before sliding into the corner. Each gap between
finished frames counts for at most 50 ms so a long startup stall cannot
use up that time. Starting or cancelling a login leaves the timer alone.
A small gold spinner turns while the title is up.
When the scene is ready, the painting and logo fade together over a second.
There is still a 15-second limit from the first game frame with the cover,
including time spent preparing the painting. At that limit the login form
or server list opens over the still lake. The lake stays for this
visit, even if the scene finishes loading a moment later. You can type during
loading. Automatic logins and scripts continue throughout.

We made the landscape with an image generator and drew the logo ourselves.
The lettering uses Cinzel (SIL Open Font License 1.1). Only the finished
picture ships with the client.

With **Live Login Scene** off, the form opens immediately in the middle of
the painted lake, with a small **Marginal Advantage** logo at the top left.
The client skips loading the live scene. If the scene is on but fails to load
or runs too slowly, the form appears over the same lake. If the opening
logo is still up when the load fails, it moves into the corner while you
can use the form. The client skips the scene on later visits to the login
screen until you restart. If you reach the server list while the scene is
still loading, the lake stays behind the list until the scene appears.
The painting leaves when you reach character selection.

At character selection, the client reduces the interface scale if necessary
to leave room for an 800 by 600 layout, including **Enter World** and
**Quit**. This leaves your saved interface scale unchanged.

If the painting can't be displayed, the client uses the installed login
picture. If that picture is blank or missing, the client
tries the full picture from `default`,
`default_old`, then `velious`, skipping the chosen skin. If none is usable,
the controls sit on a plain background. Scripts and screenshots that do not
request the live scene keep the chosen skin's original picture, even when it is
blank.

The live scene picks a random starting point in a list of 15 creatures,
then tries them in order until it finds one the installation can draw,
move and show falling in that zone. It skips the last creature when
another is available. The zone and the hunter's size can also rule out
a creature, so some appear more often than others.

In the live scene, the creature walks and your character runs to catch up.
They keep moving between blows. Larger creatures have the same room to roam
as smaller ones and can pass partly beyond the edge of the picture.
Your character leaves room for the creature's body as it walks and falls.

While the live scene plays behind the login screen, the skin's login controls stand
at the window's right, where the scene darkens gently, with no frame round them. The
client cuts the logo over them out of the installed skin's login picture as it runs;
if that picture has no logo, it takes the logo of another installed skin, or leaves it
out. The login server button sits over the logo, the navmesh batch under the controls,
and the skin's trademark lines at the window's bottom left. The world list stays in
the middle, over the scene. In a window smaller than 800 by 600 the controls sit in
the middle over a darkened scene.

Escape backs out of an in-progress login or a list once other applicable UI
actions have been handled. Leaving character selection returns to login, not
the world list: the original login session has ended and the password is not
retained. Login failures leave their reason visible for another attempt.

Character selection starts on the character last played with this login profile on
this world, or on the first in the list if there is none or it is gone. A character
just created comes first.

Character selection previews the chosen character's dressed model standing in
its zone, on every server type the client supports. If this login profile has a
saved in-world location for that exact world and character, and the character
list names the same zone, the preview stands there. Otherwise it uses the zone's
curated spot. This affects the preview only; entering the world always uses the
server's placement. The camera keeps its usual orbit and controls.

## Create a character

Click an empty **Create New Character** slot, or press **C** at character
selection. Creation is offered on P99, Titanium EQEmu, Quarm and TAKP when fewer
than eight slots are occupied.

1. Type a name or choose Generate name, then choose race, class and gender.
2. Choose a face and the appearance options offered for that race and gender.
   The installed model shows the result; turn it, switch to a face close-up,
   or choose Randomize appearance.
3. Distribute the stat points using +/-, or choose Suggested allocation.
4. Choose a deity and starting city, review the choices, then Create Character.
   Titanium EQEmu also offers starting in its tutorial.

Race/class choices follow the session's era policy and reported expansion mask.
Changing race or class resets the stat allocation and reconciles deity/city
choices. The form enforces base stats, the point budget and each stat's limit;
it sends the correct city index or zone ID for the protocol generation. P99
uses classic faces. Titanium EQEmu, Quarm and TAKP offer Luclin hair, beard,
eye, head-detail and tattoo choices where the race supports them. Preview models,
textures and color palettes come from the local installation.

Generate name asks P99/Titanium worlds for a suggestion. EQMac worlds do not
map that request, so Quarm and TAKP use a local generator, as their normal client
does. Its phonemes are original data, not the official client's name tables.
Generating a name does not reserve it. The server still approves the name when
you submit; it can refuse names or custom combinations. Late suggestions cannot
replace manual edits, a different draft, or a character already submitted.

Enter advances pages and submits on the final page. Tab toggles name editing;
Ctrl+A replaces the name. Cancel or Escape discards an unsent draft. A refusal
keeps the draft editable. While waiting, editing and duplicate submission are
blocked; Disconnect leaves the session. After a 60-second timeout, reconnect and
check the character list before retrying. Success returns to the refreshed list
with the new character selected; Enter World remains a separate action.

To delete a character where the server offers deletion, select it and choose
Delete Character (Delete on the keyboard). The confirmation names the exact
character; Yes submits once, and No cancels. Any new character list invalidates
an unanswered confirmation. Creation and Enter World wait while a submitted
attempt is uncertain. Back / Disconnect stays available, including in the
fallback list; reconnect to inspect the list if the outcome is unconfirmed.

The client reports a character absent only when a refreshed list omits that name.
This is a list observation, not a correlated deletion acknowledgment or proof of
permanent removal. A name still listed, a timeout, or a disconnect proves no
deletion outcome. The optional script commands use the same ordinary policies
and sender; `delete NAME confirm NAME` requires the exact listed spelling.

## Login presets

`login-servers.txt` lives in this client's settings directory. First launch seeds
Project 1999, Project Quarm, Local EQEmu and Local TAKP presets. Local emulator
presets need an explicit host; they do not guess that a loopback listener is the
right service. Project 1999, TAKP, Quarm, and public EQEmu servers are fine to
support, develop for, and connect to; connecting to these previously protected
servers requires explicit human approval at all times. For example, this is fake
local configuration, not credentials:

```ini
# eq-client login servers v1
last = Home server

[Home server]
type = eqemu
host = 192.168.1.20
port = 5998
installation = C:\EverQuest
```

The type is `p99`, `quarm`, `eqemu` or `takp`. `--preset "Home server"` selects
one by name. For a preset needing a different installation, name it in the file
or start the client from that installation's folder.

A new player's login screen starts on Project 1999, and after that on the preset last
played. Nothing connects until you press Connect.

A script plays on Project 1999 only if the launch names its login server, with
`--preset`, `EQ_PRESET`, `EQ_PROTOCOL` or `EQ_LOGIN_HOST`. Without one of these, its
`login()` step stops there, and `--online` with `--script` or `--script-control`
refuses to start.

The client remembers the last preset, account name, world and installation, but
never stores a password in this file. It changes only the lines for these, so you
can edit the rest while it runs. Your edits count from the next start. The client
may seed account/world choices from the installed Titanium client's `eqhost.txt`
and `eqlsPlayerData.ini`; these are read only. Presets and character settings still
contain identifying information and should stay private.

## Optional automatic login

Interactive login is the normal entry point. Launchers can skip individual
screens using these options:

| Option or environment | Effect |
| --- | --- |
| `--preset`, `EQ_PRESET` | Choose the starting login preset |
| `--online` | Skip login fields using `EQ_ACCOUNT` and `EQ_PASSWORD` |
| `EQ_PROTOCOL` | Choose `p99` (default), `quarm`, `eqemu` or `takp` when selecting a launch preset by type |
| `EQ_LOGIN_HOST`, `EQ_LOGIN_PORT` | Override the launch login endpoint |
| `--server`, `EQ_SERVER` | Choose the exact listed world name without its picker |
| `--character`, `EQ_CHARACTER` | Enter a named character without its picker |
| `--session-seconds` | End each network session after this many seconds, including admission |

World/character overrides apply to the starting preset. Omit them to retain
selection screens. For P99, choose the Blue or Green entry from the live world
list; its displayed name is the value to use for `--server`.

Account/password values are environment inputs, never command-line arguments.
Use a private launcher or secret manager; do not save them in shared scripts or
screenshots. For Quarm, select its preset (or `EQ_PROTOCOL=quarm` for an automatic
launch) and a TAKP directory. [Support](../SUPPORT.md) says where to see what
Quarm offers.

The window's close action cancels and joins the session worker. Camp provides the
game's normal logout flow where offered. Before reconnecting a character from
another client, allow the server's logout timeout if it has not released the
previous session.

If TAKP or Quarm closes the connection, the login screen distinguishes
a disconnect during login from one while entering a zone. After a quick
reconnect, the previous character may still be in the world. The server
does not say why it closed the connection. Wait a little before trying
again. The client does not retry automatically.

## Computer name and addresses

At P99 world login, the client sends its computer name and local IPv4
addresses. On Linux it uses the system name before the first dot, keeping
letters A–Z, digits and internal hyphens, up to 15 characters. A missing
or empty name or `localhost` becomes `EQCLIENT`. Windows keeps its existing
computer name handling.

On Windows and Linux the list includes loopback and addresses on active
physical Ethernet and Wi-Fi cards. The client does not add VPN or virtual
adapters to the list. If it cannot read a physical address, for example
when a virtual switch holds the LAN address, it sends loopback and the
connection's own IPv4 address as before. That address can belong to a
virtual adapter. On Windows the client starts reading the cards in the
background at login. If the list is still missing two seconds after the
world asks, the same fallback applies for that session. This is separate
from the weekly report.

## Machine information

Before world entry, P99 sessions send a weekly machine report. It includes
the processor name, graphics card description, the game window's last nonzero
size in physical pixels and the desktop mode of the monitor holding the window.

All platforms use the Windows 11 compatibility profile. The version field
contains 6.2, the answer Windows 11 gave a 32-bit test program built with
Titanium's manifest settings. The report limits physical memory to 2,048 MiB
and gives the program a 2,048 MiB virtual address space. Its texture memory
estimate comes from two matching Direct3D 9 measurements on Windows 11.

The client saves the last report date in its own `eqclient.ini` and leaves
the installation's configuration unchanged. Other server policies do
not request this report in the locked networking revision. Some field
mappings on other platforms remain provisional.
