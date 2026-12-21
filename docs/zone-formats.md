# Ordinary zone archives

A zone's own archive is chosen from the installed files and one player choice,
the same way for every zone. No zone is named in the rule, and no server is
asked: none says which version of a zone it runs.

1. The layout's archive, when it is installed: the classic S3D by default, or
   the EQG with the Revamped Zones option on.
   An EQG with no zone descriptor in it or beside it places nothing and does not
   count beside a classic archive.
2. Otherwise the other archive, when that one is installed. The EQG is read
   through a bounded route for a first local geometry and region view.
3. Otherwise the read reports the missing classic archive.

The rule lives in one function, `archives::zone_file`. A Titanium-family
installation has Bazaar only as an EQG and uses it under either layout. The
option matters for the zones it carries both ways: Lavastorm, Nektulos, the Arena
and two tutorial zones.

The original program (`eqgame.exe` 0x444116) always tries the EQG first and
takes the S3D only when that load fails, which an archive with no descriptor
does not make it do. The option follows it; the default does
not, because the classic zones are the ones this client is for.

The option belongs to the character and is read as a zone starts loading. The
scene, its collision and regions, the walking map built over them and the
session's own zone-line reads all follow that one reading, `LayoutInForce`,
until the next zone. The login screen's walking-map batch runs before a
character is chosen and covers the default layout.

A chosen EQG that is malformed, inaccessible or unsupported reports an error
instead of quietly loading another world. This is a conservative admission
policy, not a claim to reproduce every original partial-archive fallback. An
EQG beside a classic archive is not read and cannot break the zone.

Scene geometry, collision-only reads, region reads and navigation discovery
share that choice. The supported profile requires one raw terrain root,
complete boneless model definitions, supported ordinary/passable face flags,
finite geometry and representable positive-scale placements. Unread skeletons,
actor lists, extra terrain roots, ambiguous model identities and region
transforms or zone-line numbers that cannot be represented are refused. Navigation checks the current geometry and liquid
identity rather than trusting a cache entry from a different source. Moving
an ATP boundary alone does not alter the walkable mesh.

The descriptor is the file beside the archive with the archive's name and the
extension `.zon`, in any case, or without one the archive's own `.zon` member,
whatever its name: the original looks for the extension and never compares the
name with the zone (`EQGraphicsDX9.dll` 0x10054d10). The one beside is version 2
and the member version 1, and either in the other's place is refused. They hold
the same records but for two things: version 2 gives every placement its own
vertex colors, which are not drawn, and its first placement is the terrain's and
places no model.

Its region volumes take their meaning from their tags by the same rules as a
classic zone's regions, since the original reads both through one callback:
`AWT`, `ALV` and `AVW` volumes are water, lava and Velious water, and `ATP`
volumes are zone lines, numbered by the digits after the prefix or zero without
any. A zone line whose number no reference can hold, or whose tag is damaged
right after the prefix, refuses the zone rather than losing an exit; a volume
with any other unknown tag is dry. Where volumes overlap, the one listed first
decides. More than 1,024 volumes, or 128 in one place, are refused.

The actor catalog includes supported model definitions from the selected
archive even when the descriptor does not place them. Catalog membership does
not create static placements or floor collision. Additional actor archives
listed by installation sidecars are not imported by this route.

The initial EQG view uses the existing diffuse-only, opaque material
presentation and supported static descriptor point lights. It omits EQGP
packed baked light and does not reproduce chroma-key, secondary-texture,
normal-map or glow shader behavior. This is not complete original graphics
support. None of these visual limitations changes the mandatory static
collision or region admission checks. Collision-only and region reads do not
decode images.
