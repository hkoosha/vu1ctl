# VU1 protocol and hardware boundaries

The independent library owns serial transactions and controller state. The
service owns file persistence, sockets and CLI dispatch. Neither uses an async
runtime or a database. No authentication or per-dial grants are implemented.

## Hardware evidence

- The
  [manufacturer product introduction](http://www.quietpcusa.com/Assets/downloads/vu1_product_intro.pdf),
  page 2, specifies the 200×144, 1.5-inch display. Image decoding rejects other
  dimensions; it never crops or stretches. This is a product specification, not
  an inference from the old web preview.
- [Official backlight documentation](https://docs.vudials.com/api/dial_UID_backlight/)
  explicitly describes a 0–100% backlight range rather than 0–255. Public Rust,
  RPC and CLI RGB channels remain 8-bit. Only serial encoding computes
  `(u16::from(channel) * 100 + 127) / 255`; ACK-confirmed state retains the
  requested 8-bit values. The resulting brightness is quantized, not physically
  measured. The serial command keeps the legacy five-byte RGBW form, the only
  one known to be accepted, but the white channel lights nothing on VU1 dials
  (white 255 stayed dark on hardware). It is not exposed; its byte is always
  sent as 100, the wire maximum.
- Legacy generated `server/dials/Comms_Hub_Gauge.py` declares a 1100-byte dial
  receive buffer, 100 device slots and 12-byte UIDs. The sender's established
  image sequence uses 1000 image bytes plus index, with 200 ms chunk pacing.
  These are preserved rather than deriving a larger chunk from differently named
  hub constants. `dial rx-buffer` queries hardware capacity.

Firmware source/RX behavior and all physical command acceptance still require a
physical hub smoke run. Emulator transcripts prove host behavior only.

## Wire framing

115200 baud, 8N1, exclusive blocking ownership. Commands: `>CCDDLLLL` followed
by exactly `LLLL` payload bytes in ASCII hexadecimal, then CRLF. Replies begin
with `<`, use the same header and echo the command byte. Multi-byte values are
big-endian. Data types: none 01, single 02, multiple 03, key/value 04, status
05. Status is numeric: only zero succeeds. Captured percent ACK:
`<0305000400000000`. Known legacy status widths are two/four bytes; unknown
numeric status values remain available in errors.

Percent command for index 0, value 50: `>030400020032` plus CRLF. Raw write for
index 0, value 65535: `>0104000300FFFF`. Backlight full red on index 0 (fifth
byte: the unlit white channel at 100): `>130300050064000064`. UID replies
contain exactly 12 bytes. Easing queries contain four consecutive big-endian u32
values: needle step/period, backlight step/period. Query payloads require valid
non-status data types and operation-specific exact shapes.

Debug and other-command replies are skipped within a bounded deadline. Serial
timeout triggers bounded drain/resynchronization. The protocol has no request
ID: a late ACK for an earlier invocation of the same command cannot be perfectly
correlated. A timeout is not proof a destructive operation was cancelled; do not
automatically replay reset, calibration or provisioning.

## Delivery and streams

Admission is not hardware delivery. Generations report accepted, delivered,
superseded or failed. ACKed means accepted by the hub, not measured physical
position. Desired state remains distinct from confirmed state. Unsent value and
color updates coalesce; revision invalidation prevents stale admitted samples
from undoing disruptive configuration changes, but cannot unsend bus traffic.

Raw Unix/TCP RPC uses four-byte big-endian JSON lengths. HTTP/1.1 shares TCP and
dispatches bodies by Content-Type, JSON when omitted. JSON commands use version
1, request ID, operation and arguments. Image uploads are source bytes, not
daemon-local filesystem paths.

Selected-dial data is numbers plus a negotiated delimiter, without JSON, UID,
length prefix or sequence fields. Needle defaults to unsigned big-endian binary
with delimiter 255; individual RGB channels default to decimal ASCII with
delimiter 255. Binary RGB with a reserved delimiter cannot represent the full
domain and is rejected. Frames are 1–8 bytes. The ninth non-delimiter byte
discards the entire frame until a delimiter; the 1000th consecutive byte without
a delimiter closes the connection/session. Partial state spans reads/datagrams.

UDP has separate control/data endpoints, at most 1200-byte datagrams, bounded
sessions and control deduplication. It is best-effort: loss, duplication and
reordering cannot be repaired or identified by this raw format. Reused data
endpoints cannot distinguish late old-session packets. Endpoint binding/stream
IDs are demultiplexing, not authentication. Finish/closure replies are not proof
of reliable delivery.
