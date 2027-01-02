\ forth-ha/src/mqtt.fth — Pure Forth MQTT 3.1.1 Wire Client (Zero-Malloc)
\ Supports CONNECT (with LWT homeassistant/status=offline), CONNACK, PUBLISH QoS 0/1,
\ PUBACK, SUBSCRIBE, PINGREQ/PINGRESP, automatic birth message & reconnect.

VARIABLE MQTT-FD          -1 MQTT-FD !
VARIABLE MQTT-CONNECTED   FALSE MQTT-CONNECTED !
VARIABLE MQTT-PKT-ID      1 MQTT-PKT-ID !
VARIABLE MQTT-LAST-TX-NS  0 MQTT-LAST-TX-NS !
VARIABLE MQTT-LAST-TRY-NS 0 MQTT-LAST-TRY-NS !

128 BUFFER: MQTT-HOST-BUF
VARIABLE MQTT-HOST-LEN    0 MQTT-HOST-LEN !
VARIABLE MQTT-PORT        1883 MQTT-PORT !

\ Deferred hooks wired by discovery.fth / main.fth
VARIABLE HOOK-MQTT-MSG          0 HOOK-MQTT-MSG !
VARIABLE HOOK-MQTT-CONNECTED    0 HOOK-MQTT-CONNECTED !
VARIABLE HOOK-MQTT-DISCONNECTED 0 HOOK-MQTT-DISCONNECTED !

\ Receive buffer (64 KiB linear shift buffer)
65536 CONSTANT MQTT-RX-CAP
MQTT-RX-CAP BUFFER: MQTT-RX-BUF
VARIABLE MQTT-RX-LEN   0 MQTT-RX-LEN !

\ Helper: next 16-bit MQTT packet id (1..65535)
: MQTT-NEXT-ID ( -- id )
  MQTT-PKT-ID @ DUP 1+ DUP 65535 > IF DROP 1 THEN MQTT-PKT-ID ! ;

\ Append 2-byte big-endian u16 to StrBuf
: SB-BE16 ( u16 sb -- )
  2DUP SWAP 8 RSHIFT 255 AND SWAP SB-C
  SWAP 255 AND SWAP SB-C ;

\ Append MQTT length-prefixed string (BE16 + bytes) to StrBuf
: SB-MSTR ( addr u sb -- )
  >R DUP R@ SB-BE16 R> SB-S ;

\ Append MQTT variable-length remaining length (1..4 bytes) to StrBuf
VARIABLE MRL-V  VARIABLE MRL-SB
: SB-REMLEN ( len sb -- )
  MRL-SB ! MRL-V !
  BEGIN
    MRL-V @ 127 AND
    MRL-V @ 7 RSHIFT MRL-V !
    MRL-V @ 0> IF 128 OR THEN
    MRL-SB @ SB-C
    MRL-V @ 0=
  UNTIL ;

\ Send raw buffer on MQTT socket; close & mark disconnected on failure
: MQTT-SEND ( addr u -- ok )
  MQTT-FD @ 0< IF 2DROP FALSE EXIT THEN
  MQTT-FD @ -ROT SYS-WRITE
  0>= IF
    SYS-NOW-NS MQTT-LAST-TX-NS !
    TRUE
  ELSE
    MQTT-FD @ SYS-CLOSE
    -1 MQTT-FD !
    MQTT-CONNECTED @ IF
      FALSE MQTT-CONNECTED !
      HOOK-MQTT-DISCONNECTED @ 0<> IF HOOK-MQTT-DISCONNECTED @ EXECUTE THEN
    THEN
    FALSE
  THEN ;

\ Send MQTT 3.1.1 CONNECT packet with LWT: homeassistant/status -> "offline"
\ Variable header: "MQTT" (6) + level=4 (1) + flags=0x06 (clean_session | will_flag) (1) + keepalive=60 (2) = 10
\ Payload: client_id + will_topic + will_msg
: MQTT-SEND-CONNECT ( -- ok )
  SB-TMP4 SB-RESET
  S" MQTT" SB-TMP4 SB-MSTR
  4 SB-TMP4 SB-C             \ Protocol Level 4 (3.1.1)
  6 SB-TMP4 SB-C             \ Connect flags: CleanSession(0x02) | WillFlag(0x04)
  60 SB-TMP4 SB-BE16         \ Keep Alive 60s
  S" forth-ha" SB-TMP4 SB-MSTR
  S" homeassistant/status" SB-TMP4 SB-MSTR
  S" offline" SB-TMP4 SB-MSTR
  SB-MQTT-OUT SB-RESET
  0x10 SB-MQTT-OUT SB-C      \ CONNECT
  SB-TMP4 SB-LEN SB-MQTT-OUT SB-REMLEN
  SB-TMP4 SB-STR SB-MQTT-OUT SB-S
  SB-MQTT-OUT SB-STR MQTT-SEND ;

\ Send MQTT SUBSCRIBE (single topic filter, QoS 0)
: MQTT-SUBSCRIBE ( topic u -- )
  MQTT-FD @ 0< IF 2DROP EXIT THEN
  SB-TMP4 SB-RESET
  MQTT-NEXT-ID SB-TMP4 SB-BE16
  SB-TMP4 SB-MSTR
  0 SB-TMP4 SB-C             \ Requested QoS 0
  SB-MQTT-OUT SB-RESET
  0x82 SB-MQTT-OUT SB-C      \ SUBSCRIBE (flags=0010)
  SB-TMP4 SB-LEN SB-MQTT-OUT SB-REMLEN
  SB-TMP4 SB-STR SB-MQTT-OUT SB-S
  SB-MQTT-OUT SB-STR MQTT-SEND DROP ;

\ Send MQTT PUBLISH: ( topic tu payload pu qos retain -- )
VARIABLE MP-TA  VARIABLE MP-TL  VARIABLE MP-PA  VARIABLE MP-PL
VARIABLE MP-QOS VARIABLE MP-RET VARIABLE MP-HDR
: MQTT-PUBLISH ( topic tu payload pu qos retain -- )
  MP-RET ! MP-QOS ! MP-PL ! MP-PA ! MP-TL ! MP-TA !
  MQTT-FD @ 0< IF EXIT THEN
  0x30
  MP-QOS @ 1 = IF 0x02 OR THEN
  MP-RET @ 0<> IF 0x01 OR THEN
  MP-HDR !
  \ Calculate remaining length = 2 + tlen + (qos?2:0) + plen
  2 MP-TL @ + MP-QOS @ 1 = IF 2 + THEN MP-PL @ +
  SB-MQTT-OUT SB-RESET
  MP-HDR @ SB-MQTT-OUT SB-C
  SB-MQTT-OUT SB-REMLEN
  MP-TA @ MP-TL @ SB-MQTT-OUT SB-MSTR
  MP-QOS @ 1 = IF MQTT-NEXT-ID SB-MQTT-OUT SB-BE16 THEN
  MP-PA @ MP-PL @ SB-MQTT-OUT SB-S
  SB-MQTT-OUT SB-STR MQTT-SEND DROP ;

\ Send PUBACK for QoS 1 incoming publish
: MQTT-SEND-PUBACK ( pkt-id -- )
  SB-MQTT-OUT SB-RESET
  0x40 SB-MQTT-OUT SB-C
  2 SB-MQTT-OUT SB-C
  SB-MQTT-OUT SB-BE16
  SB-MQTT-OUT SB-STR MQTT-SEND DROP ;

\ Send PINGREQ
: MQTT-SEND-PINGREQ ( -- )
  SB-MQTT-OUT SB-RESET
  0xC0 SB-MQTT-OUT SB-C
  0 SB-MQTT-OUT SB-C
  SB-MQTT-OUT SB-STR MQTT-SEND DROP ;

\ Disconnect cleanly (or on EOF/error)
: MQTT-DROP-CONN ( -- )
  MQTT-FD @ 0>= IF
    MQTT-FD @ SYS-CLOSE
    -1 MQTT-FD !
  THEN
  0 MQTT-RX-LEN !
  MQTT-CONNECTED @ IF
    FALSE MQTT-CONNECTED !
    HOOK-MQTT-DISCONNECTED @ 0<> IF HOOK-MQTT-DISCONNECTED @ EXECUTE THEN
  THEN ;

\ Try connecting to broker if disconnected (throttled via tick counter so frozen oracle clock never stalls retries)
VARIABLE MQTT-RETRY-TICKS   0 MQTT-RETRY-TICKS !
: MQTT-ENSURE-CONN ( -- )
  MQTT-FD @ 0>= IF EXIT THEN
  MQTT-HOST-LEN @ 0<= IF EXIT THEN
  MQTT-RETRY-TICKS @ DUP 0> IF 1- MQTT-RETRY-TICKS ! EXIT THEN DROP
  20 MQTT-RETRY-TICKS !
  MQTT-HOST-BUF MQTT-HOST-LEN @ MQTT-PORT @ SYS-TCP-CONNECT
  DUP 0< IF DROP EXIT THEN
  0 MQTT-RETRY-TICKS !
  MQTT-FD !
  0 MQTT-RX-LEN !
  MQTT-SEND-CONNECT 0= IF MQTT-DROP-CONN THEN ;

\ Handle one decoded MQTT packet: ( hdr body-addr body-len -- )
VARIABLE MHD-HDR  VARIABLE MHD-A  VARIABLE MHD-L
VARIABLE MHD-TL   VARIABLE MHD-TA VARIABLE MHD-PA VARIABLE MHD-PL
VARIABLE MHD-QOS  VARIABLE MHD-RET

: MQTT-HANDLE-PKT ( hdr body-addr body-len -- )
  MHD-L ! MHD-A ! MHD-HDR !
  MHD-HDR @ 4 RSHIFT 15 AND
  \ CONNACK (2)
  DUP 2 = IF
    DROP
    MHD-L @ 2 >= IF
      MHD-A @ 1+ C@ 0= IF
        TRUE MQTT-CONNECTED !
        \ Subscribe to HA discovery prefix first, then notify hooks & send birth!
        S" homeassistant/#" MQTT-SUBSCRIBE
        HOOK-MQTT-CONNECTED @ 0<> IF HOOK-MQTT-CONNECTED @ EXECUTE THEN
        S" homeassistant/status" S" online" 0 FALSE MQTT-PUBLISH
      ELSE
        MQTT-DROP-CONN
      THEN
    THEN
    EXIT
  THEN
  \ PUBLISH (3)
  DUP 3 = IF
    DROP
    MHD-L @ 2 < IF EXIT THEN
    MHD-HDR @ 1 RSHIFT 3 AND MHD-QOS !
    MHD-HDR @ 1 AND 0<> MHD-RET !
    MHD-A @ C@ 8 LSHIFT MHD-A @ 1+ C@ OR MHD-TL !
    2 MHD-TL @ + MHD-L @ > IF EXIT THEN
    MHD-A @ 2 + MHD-TA !
    MHD-A @ 2 + MHD-TL @ + MHD-PA !
    MHD-L @ 2 - MHD-TL @ - MHD-PL !
    MHD-QOS @ 0> IF
      MHD-PL @ 2 < IF EXIT THEN
      MHD-PA @ C@ 8 LSHIFT MHD-PA @ 1+ C@ OR
      MHD-QOS @ 1 = IF MQTT-SEND-PUBACK ELSE DROP THEN
      2 MHD-PA +!  -2 MHD-PL +!
    THEN
    HOOK-MQTT-MSG @ 0<> IF
      MHD-TA @ MHD-TL @ MHD-PA @ MHD-PL @ MHD-RET @
      HOOK-MQTT-MSG @ EXECUTE
    THEN
    EXIT
  THEN
  \ PUBACK(4), SUBACK(9), UNSUBACK(11), PINGRESP(13) — ignore cleanly
  DROP ;

\ Drain & parse all complete MQTT packets currently in MQTT-RX-BUF
VARIABLE MP-POS  VARIABLE MP-MULT  VARIABLE MP-VAL  VARIABLE MP-HDR
VARIABLE MP-RL   VARIABLE MP-TOT   VARIABLE MP-OK

: MQTT-PARSE-RX ( -- )
  BEGIN
    MQTT-RX-LEN @ 2 < IF EXIT THEN
    MQTT-RX-BUF C@ MP-HDR !
    1 MP-POS !  1 MP-MULT !  0 MP-VAL !  FALSE MP-OK !
    BEGIN
      MP-POS @ MQTT-RX-LEN @ >= IF EXIT THEN  \ need more bytes
      MQTT-RX-BUF MP-POS @ + C@
      1 MP-POS +!
      DUP 127 AND MP-MULT @ * MP-VAL +!
      MP-MULT @ 128 * MP-MULT !
      128 AND 0= IF TRUE MP-OK ! ELSE
        MP-POS @ 5 >= IF MQTT-DROP-CONN EXIT THEN
      THEN
      MP-OK @
    UNTIL
    MP-VAL @ MP-RL !
    MP-POS @ MP-RL @ + MP-TOT !
    MP-TOT @ MQTT-RX-CAP > IF MQTT-DROP-CONN EXIT THEN
    MP-TOT @ MQTT-RX-LEN @ > IF EXIT THEN  \ wait for full payload
    \ Dispatch packet (copy out or handle in place before shifting)
    \ IMPORTANT: HOOK-MQTT-MSG may trigger MQTT-DROP-CONN or publish, not modify RX-BUF.
    \ Save tot, shift RX buffer AFTER dispatch? Better: copy packet or shift after,
    \ using local vars saved on return stack in case of anything? No re-entry into MQTT-PARSE-RX.
    MP-TOT @ >R
    MP-HDR @ MQTT-RX-BUF MP-POS @ + MP-RL @ MQTT-HANDLE-PKT
    R> MP-TOT !
    MQTT-FD @ 0< IF EXIT THEN
    MQTT-RX-LEN @ MP-TOT @ - DUP MQTT-RX-LEN !
    DUP 0> IF
      MQTT-RX-BUF MP-TOT @ + MQTT-RX-BUF ROT CMOVE
    ELSE DROP THEN
  AGAIN ;

\ Read available bytes from MQTT socket and dispatch packets
: MQTT-ON-READABLE ( -- )
  MQTT-FD @ 0< IF EXIT THEN
  BEGIN
    MQTT-RX-CAP MQTT-RX-LEN @ - DUP 0<= IF DROP MQTT-DROP-CONN EXIT THEN
    MQTT-FD @ MQTT-RX-BUF MQTT-RX-LEN @ + ROT SYS-READ
    DUP -2 = IF DROP EXIT THEN     \ EAGAIN: done for now
    DUP 0<= IF DROP MQTT-DROP-CONN EXIT THEN
    MQTT-RX-LEN +!
    MQTT-PARSE-RX
    MQTT-FD @ 0< IF EXIT THEN
  AGAIN ;

\ Periodic MQTT maintenance (reconnect + keepalive ping every 20s)
: MQTT-TICK ( -- )
  MQTT-FD @ 0< IF
    MQTT-ENSURE-CONN EXIT
  THEN
  MQTT-CONNECTED @ IF
    SYS-NOW-NS MQTT-LAST-TX-NS @ - 20000000000 >= IF
      MQTT-SEND-PINGREQ
    THEN
  THEN ;
