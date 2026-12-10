# The NIRUAUVI frame protocol (version 1)

One service per user listens on a `SOCK_SEQPACKET` Unix socket at
`$XDG_RUNTIME_DIR/niruauvi/sock` (the folder is 0700). Every message is one
packet: it arrives whole or not at all. All numbers are little endian.

## Starting the service

Connect. When nothing answers, run `niruauvi daemon --detach` (it returns once
the socket listens; a second service started at the same time sees the first
one's lock and exits) and connect again. The service leaves three seconds
after its last consumer.

## Consumer to service: hello (16 bytes)

Send one at the start, and again whenever other parameters are wanted.

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `NAV1` |
| 4 | 2 | bands per channel, 0 to 512 (0: levels only) |
| 6 | 1 | frames per second, 1 to 240 |
| 7 | 1 | flags: 1 stereo (else a mono mix), 2 raw (no auto sensitivity), 4 wave |
| 8 | 2 | lowest frequency in Hz (0: 40) |
| 10 | 2 | highest frequency in Hz (0: 16000) |
| 12 | 2 | wave points per channel (0: 256), used with flag 4 |
| 14 | 2 | reserved, 0 |

A packet that is not a hello ends the connection.

## Service to consumer: frame

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `NAF1` |
| 4 | 4 | sequence number |
| 8 | 8 | capture time of the newest sample, CLOCK_MONOTONIC nanoseconds |
| 16 | 1 | flags: 1 silent, 2 stereo, 4 wave |
| 17 | 1 | channels C (1 or 2) |
| 18 | 2 | bands per channel B |
| 20 | 2 | wave points per channel W (0 without flag 4) |
| 22 | 2 | reserved, 0 |
| 24 | 4C | per channel: RMS level u16, peak level u16 (0 to 65535 = 0 to full scale) |
| | 2BC | per channel: B band heights u16 (0 to 65535 = 0 to 1), lowest band first |
| | 2WC | per channel: W wave samples i16 |

A frame is `24 + 4C + 2BC + 2WC` bytes: 288 bytes for 64 stereo bands.

Band heights are display heights: auto sensitivity has been applied (unless
the raw flag was set) and both channels share one scale, so left and right
compare. Levels are not scaled: an RMS of 0.5 is -6 dBFS.

## Pace and silence

Frames come on absolute CLOCK_MONOTONIC deadlines at the requested rate. A
consumer that is slow to read loses frames (the service never blocks on one
consumer); it should drain the socket and draw the newest frame.

After a second without sound the service sends one frame with the silent flag
(all zero) and then nothing until sound returns. A consumer then lets its
picture settle and sleeps: there is nothing to wake it.

## Versions

A later version changes the magics. A consumer that gets a frame with an
unknown magic should close the connection and say the service is too new or
too old.
