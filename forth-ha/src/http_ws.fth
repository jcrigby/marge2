\ forth-ha/src/http_ws.fth — Pure Forth HTTP/1.1 REST API & RFC 6455 WebSocket Server
\ Zero-malloc, non-blocking, supports keep-alive HTTP/1.1 + concurrent WS clients,
\ Bearer auth, all HA REST & WS endpoints, /api/oracle_clock/advance, and /api/forth/stats.

16 CONSTANT MAX-CONNS
0 CONSTANT CT-FREE
1 CONSTANT CT-HTTP
2 CONSTANT CT-WS-AUTH   \ upgraded to WS, awaiting auth message
3 CONSTANT CT-WS-OK     \ authenticated WS client

32768 CONSTANT CONN-RX-CAP
\ Connection slot layout (stride 32800 B -> 16 * 32800 = 512 KiB):
\   +0  type (cell)
\   +8  fd (cell)
\   +16 rx_len (cell)
\   +24 rx_buf[32768]
32800 CONSTANT CONN-STRIDE
MAX-CONNS CONN-STRIDE * BUFFER: CONN-TABLE

\ WS Subscription table (32 slots, stride 80 B: used, conn_idx, sub_id, filter_len, filter[48])
32 CONSTANT MAX-WS-SUBS
80 CONSTANT WSS-STRIDE
MAX-WS-SUBS WSS-STRIDE * BUFFER: WSS-TABLE

\ Auth token & timezone configuration (set by main.fth)
128 BUFFER: CFG-TOKEN      VARIABLE CFG-TOKEN-L    0 CFG-TOKEN-L !
 64 BUFFER: CFG-TZ         VARIABLE CFG-TZ-L       0 CFG-TZ-L !
VARIABLE HTTP-LISTEN-FD   -1 HTTP-LISTEN-FD !

: CONN-BASE ( i -- a ) CONN-STRIDE * CONN-TABLE + ;
: CONN-TYPE@ ( i -- t ) CONN-BASE @ ;
: CONN-TYPE! ( t i -- ) CONN-BASE ! ;
: CONN-FD@   ( i -- fd ) CONN-BASE 8 + @ ;
: CONN-FD!   ( fd i -- ) CONN-BASE 8 + ! ;
: CONN-RXL@  ( i -- n ) CONN-BASE 16 + @ ;
: CONN-RXL!  ( n i -- ) CONN-BASE 16 + ! ;
: CONN-RXB   ( i -- a ) CONN-BASE 24 + ;

: WSS-BASE ( i -- a ) WSS-STRIDE * WSS-TABLE + ;

: CONN-INIT-ALL ( -- )
  CONN-TABLE MAX-CONNS CONN-STRIDE * ERASE
  MAX-CONNS 0 DO -1 I CONN-FD! LOOP
  WSS-TABLE MAX-WS-SUBS WSS-STRIDE * ERASE ;

: CONN-CLOSE ( ci -- )
  DUP CONN-FD@ DUP 0>= IF SYS-CLOSE ELSE DROP THEN
  \ Remove any WS subscriptions owned by this connection
  MAX-WS-SUBS 0 DO
    I WSS-BASE @ 0<> I WSS-BASE 8 + @ 2 PICK = AND IF
      I WSS-BASE WSS-STRIDE ERASE
    THEN
  LOOP
  DUP CONN-BASE 24 ERASE
  DUP CT-FREE SWAP CONN-TYPE!
  -1 SWAP CONN-FD! ;

: CONN-ACCEPT-NEW ( -- )
  BEGIN
    HTTP-LISTEN-FD @ SYS-TCP-ACCEPT
    DUP 0< IF DROP EXIT THEN
    \ Find free slot
    -1 MAX-CONNS 0 DO I CONN-TYPE@ CT-FREE = IF DROP I LEAVE THEN LOOP
    DUP 0< IF DROP SYS-CLOSE ELSE
      DUP CT-HTTP SWAP CONN-TYPE!
      DUP 0 SWAP CONN-RXL!
      CONN-FD!
    THEN
  AGAIN ;

\ ---- RFC 6455 WebSocket Frame Encoder ----
10 BUFFER: WS-HDR-BUF
VARIABLE WSF-CI  VARIABLE WSF-LEN
: WS-SEND-FRAME ( ci opcode payload plen -- )
  WSF-LEN ! >R >R WSF-CI !
  WSF-CI @ CONN-FD@ 0< IF R> DROP R> DROP EXIT THEN
  \ Build frame header: FIN(0x80)|opcode + length (unmasked server->client)
  R> 128 OR WS-HDR-BUF C!
  WSF-LEN @ 126 < IF
    WSF-LEN @ WS-HDR-BUF 1+ C!
    WSF-CI @ CONN-FD@ WS-HDR-BUF 2 SYS-WRITE DROP
  ELSE WSF-LEN @ 65536 < IF
    126 WS-HDR-BUF 1+ C!
    WSF-LEN @ 8 RSHIFT 255 AND WS-HDR-BUF 2 + C!
    WSF-LEN @ 255 AND WS-HDR-BUF 3 + C!
    WSF-CI @ CONN-FD@ WS-HDR-BUF 4 SYS-WRITE DROP
  ELSE
    127 WS-HDR-BUF 1+ C!
    0 WS-HDR-BUF 2 + C! 0 WS-HDR-BUF 3 + C! 0 WS-HDR-BUF 4 + C! 0 WS-HDR-BUF 5 + C!
    WSF-LEN @ 24 RSHIFT 255 AND WS-HDR-BUF 6 + C!
    WSF-LEN @ 16 RSHIFT 255 AND WS-HDR-BUF 7 + C!
    WSF-LEN @ 8 RSHIFT 255 AND WS-HDR-BUF 8 + C!
    WSF-LEN @ 255 AND WS-HDR-BUF 9 + C!
    WSF-CI @ CONN-FD@ WS-HDR-BUF 10 SYS-WRITE DROP
  THEN THEN
  WSF-LEN @ 0> IF
    WSF-CI @ CONN-FD@ R> WSF-LEN @ SYS-WRITE 0< IF
      WSF-CI @ CONN-CLOSE
    THEN
  ELSE R> DROP THEN ;

: WS-SEND-TEXT ( ci addr u -- ) 1 -ROT WS-SEND-FRAME ;

\ ---- Broadcast Bus Event to All Matching WS Subscribers ----
VARIABLE WB-EA  VARIABLE WB-EL  VARIABLE WB-JA  VARIABLE WB-JL
: WS-BROADCAST-EVENT ( etype el evt-json jl -- )
  WB-JL ! WB-JA ! WB-EL ! WB-EA !
  MAX-WS-SUBS 0 DO
    I WSS-BASE @ 0<> IF
      I WSS-BASE 8 + @ CONN-TYPE@ CT-WS-OK = IF
        \ Check optional event_type filter (len=0 matches all)
        I WSS-BASE 24 + @ DUP 0= IF DROP TRUE ELSE
          I WSS-BASE 32 + SWAP WB-EA @ WB-EL @ STR=
        THEN
        IF
          SB-WS-OUT SB-RESET
          S" {" SB-WS-OUT SB-S
          S" id" I WSS-BASE 16 + @ SB-WS-OUT SB-KV-INT
          [CHAR] , SB-WS-OUT SB-C
          S" type" S" event" SB-WS-OUT SB-KV-STR
          [CHAR] , SB-WS-OUT SB-C
          S" event" WB-JA @ WB-JL @ SB-WS-OUT SB-KV-RAW
          S" }" SB-WS-OUT SB-S
          I WSS-BASE 8 + @ SB-WS-OUT SB-STR WS-SEND-TEXT
        THEN
      THEN
    THEN
  LOOP ;

\ ---- Shared Config JSON Builder ----
: BUILD-CONFIG-JSON ( sb -- )
  >R
  S" {" R@ SB-S
  S" state" S" RUNNING" R@ SB-KV-STR
  [CHAR] , R@ SB-C
  S" version" S" 2026.12.2" R@ SB-KV-STR
  [CHAR] , R@ SB-C
  S" time_zone" CFG-TZ-L @ 0> IF CFG-TZ CFG-TZ-L @ ELSE S" UTC" THEN R@ SB-KV-STR
  [CHAR] , R@ SB-C
  S" components" R@ SB-JSTR S" :[" R@ SB-S
  S" mqtt" R@ SB-JSTR [CHAR] , R@ SB-C
  S" automation" R@ SB-JSTR [CHAR] , R@ SB-C
  S" script" R@ SB-JSTR [CHAR] , R@ SB-C
  S" scene" R@ SB-JSTR [CHAR] , R@ SB-C
  S" input_boolean" R@ SB-JSTR [CHAR] , R@ SB-C
  S" input_number" R@ SB-JSTR [CHAR] , R@ SB-C
  S" input_select" R@ SB-JSTR [CHAR] , R@ SB-C
  S" input_text" R@ SB-JSTR [CHAR] , R@ SB-C
  S" input_datetime" R@ SB-JSTR
  S" ]}" R> SB-S ;

\ ---- Handle Decoded WebSocket Text Message ----
VARIABLE WM-CI  VARIABLE WM-A  VARIABLE WM-L  VARIABLE WM-ID
64 BUFFER: WM-TYPE   VARIABLE WM-TYPE-L
128 BUFFER: WM-TOK   VARIABLE WM-TOK-L
64 BUFFER: WM-DOM    VARIABLE WM-DOM-L
64 BUFFER: WM-SVC    VARIABLE WM-SVC-L
64 BUFFER: WM-EVT    VARIABLE WM-EVT-L
32 BUFFER: WM-CID

VARIABLE WSR-CI  VARIABLE WSR-ID  VARIABLE WSR-RA  VARIABLE WSR-RL
: WS-SEND-RESULT-OK ( ci id raw-result rl -- )
  WSR-RL ! WSR-RA ! WSR-ID ! WSR-CI !
  SB-WS-OUT SB-RESET
  S" {" SB-WS-OUT SB-S
  S" id" WSR-ID @ SB-WS-OUT SB-KV-INT
  [CHAR] , SB-WS-OUT SB-C
  S" type" S" result" SB-WS-OUT SB-KV-STR
  [CHAR] , SB-WS-OUT SB-C
  S" success" TRUE SB-WS-OUT SB-KV-BOOL
  [CHAR] , SB-WS-OUT SB-C
  S" result" WSR-RA @ WSR-RL @ SB-WS-OUT SB-KV-RAW
  S" }" SB-WS-OUT SB-S
  WSR-CI @ SB-WS-OUT SB-STR WS-SEND-TEXT ;

: WS-HANDLE-MSG ( ci addr len -- )
  WM-L ! WM-A ! WM-CI !
  WM-A @ WM-L @ S" type" WM-TYPE 64 J-GET-STR 0= IF DROP EXIT THEN WM-TYPE-L !

  \ Pre-auth state: expect "auth"
  WM-CI @ CONN-TYPE@ CT-WS-AUTH = IF
    WM-TYPE WM-TYPE-L @ S" auth" STR= IF
      WM-A @ WM-L @ S" access_token" WM-TOK 128 J-GET-STR IF WM-TOK-L ! ELSE DROP 0 WM-TOK-L ! THEN
      CFG-TOKEN-L @ 0= WM-TOK WM-TOK-L @ CFG-TOKEN CFG-TOKEN-L @ STR= OR IF
        CT-WS-OK WM-CI @ CONN-TYPE!
        SB-WS-OUT SB-RESET
        S" {" SB-WS-OUT SB-S
        S" type" S" auth_ok" SB-WS-OUT SB-KV-STR
        [CHAR] , SB-WS-OUT SB-C
        S" ha_version" S" 2026.12.2" SB-WS-OUT SB-KV-STR
        S" }" SB-WS-OUT SB-S
        WM-CI @ SB-WS-OUT SB-STR WS-SEND-TEXT
      ELSE
        SB-WS-OUT SB-RESET
        S" {" SB-WS-OUT SB-S
        S" type" S" auth_invalid" SB-WS-OUT SB-KV-STR
        [CHAR] , SB-WS-OUT SB-C
        S" message" S" Invalid access password or token" SB-WS-OUT SB-KV-STR
        S" }" SB-WS-OUT SB-S
        WM-CI @ SB-WS-OUT SB-STR WS-SEND-TEXT
        WM-CI @ CONN-CLOSE
      THEN
    THEN EXIT
  THEN

  WM-A @ WM-L @ S" id" J-GET-INT IF WM-ID ! ELSE DROP 0 WM-ID ! THEN

  \ ping -> pong
  WM-TYPE WM-TYPE-L @ S" ping" STR= IF
    SB-WS-OUT SB-RESET
    S" {" SB-WS-OUT SB-S
    S" id" WM-ID @ SB-WS-OUT SB-KV-INT
    [CHAR] , SB-WS-OUT SB-C
    S" type" S" pong" SB-WS-OUT SB-KV-STR
    S" }" SB-WS-OUT SB-S
    WM-CI @ SB-WS-OUT SB-STR WS-SEND-TEXT EXIT
  THEN

  \ subscribe_events
  WM-TYPE WM-TYPE-L @ S" subscribe_events" STR= IF
    -1 MAX-WS-SUBS 0 DO I WSS-BASE @ 0= IF DROP I LEAVE THEN LOOP
    DUP 0>= IF
      WSS-BASE >R
      TRUE R@ !
      WM-CI @ R@ 8 + !
      WM-ID @ R@ 16 + !
      WM-A @ WM-L @ S" event_type" WM-EVT 47 J-GET-STR IF
        DUP R@ 24 + !  WM-EVT R@ 32 + ROT CMOVE
      ELSE DROP 0 R@ 24 + ! THEN
      R> DROP
    ELSE DROP THEN
    WM-CI @ WM-ID @ S" null" WS-SEND-RESULT-OK EXIT
  THEN

  \ unsubscribe_events
  WM-TYPE WM-TYPE-L @ S" unsubscribe_events" STR= IF
    WM-A @ WM-L @ S" subscription" J-GET-INT IF
      MAX-WS-SUBS 0 DO
        I WSS-BASE @ 0<> I WSS-BASE 8 + @ WM-CI @ = AND I WSS-BASE 16 + @ OVER = AND IF
          I WSS-BASE WSS-STRIDE ERASE
        THEN
      LOOP DROP
    ELSE DROP THEN
    WM-CI @ WM-ID @ S" null" WS-SEND-RESULT-OK EXIT
  THEN

  \ get_states
  WM-TYPE WM-TYPE-L @ S" get_states" STR= IF
    SB-HTTP-OUT SB-RESET
    SB-HTTP-OUT ENT-SERIALIZE-ALL
    WM-CI @ WM-ID @ SB-HTTP-OUT SB-STR WS-SEND-RESULT-OK EXIT
  THEN

  \ get_config
  WM-TYPE WM-TYPE-L @ S" get_config" STR= IF
    SB-TMP2 SB-RESET
    SB-TMP2 BUILD-CONFIG-JSON
    WM-CI @ WM-ID @ SB-TMP2 SB-STR WS-SEND-RESULT-OK EXIT
  THEN

  \ call_service
  WM-TYPE WM-TYPE-L @ S" call_service" STR= IF
    WM-A @ WM-L @ S" domain" WM-DOM 64 J-GET-STR IF WM-DOM-L ! ELSE DROP 0 WM-DOM-L ! THEN
    WM-A @ WM-L @ S" service" WM-SVC 64 J-GET-STR IF WM-SVC-L ! ELSE DROP 0 WM-SVC-L ! THEN
    \ Merge service_data and target (if target present)
    WM-A @ WM-L @ S" service_data" J-GET JK-OBJ = IF ELSE 2DROP S" {}" THEN
    WM-A @ WM-L @ S" target" J-GET JK-OBJ = IF
      SB-TMP2 SB-RESET SB-TMP2 J-OBJ-MERGE SB-TMP2 SB-STR
    ELSE 2DROP THEN
    >R >R
    \ Call service with HA-USER-ID
    WM-DOM WM-DOM-L @ WM-SVC WM-SVC-L @ R> R> HA-USER-ID 0 0 SVC-CALL DROP
    \ Reply with context
    SB-TMP2 SB-RESET
    S" {" SB-TMP2 SB-S
    S" context" SB-TMP2 SB-JSTR S" :{" SB-TMP2 SB-S
    S" id" SC-CID-A @ SC-CID-L @ SB-TMP2 SB-KV-STR
    [CHAR] , SB-TMP2 SB-C S" parent_id" S" null" SB-TMP2 SB-KV-RAW
    [CHAR] , SB-TMP2 SB-C S" user_id" HA-USER-ID SB-TMP2 SB-KV-STR
    S" }}" SB-TMP2 SB-S
    WM-CI @ WM-ID @ SB-TMP2 SB-STR WS-SEND-RESULT-OK EXIT
  THEN

  \ fire_event
  WM-TYPE WM-TYPE-L @ S" fire_event" STR= IF
    WM-A @ WM-L @ S" event_type" WM-EVT 64 J-GET-STR IF WM-EVT-L ! ELSE DROP 0 WM-EVT-L ! THEN
    WM-A @ WM-L @ S" event_data" J-GET JK-OBJ = IF ELSE 2DROP S" {}" THEN
    WM-CID SYS-RAND-ULID DROP
    WM-EVT WM-EVT-L @ 2SWAP WM-CID 26 0 0 HA-USER-ID EMIT-BUS-EVENT
    WM-EVT WM-EVT-L @ ENG-ON-EVENT
    WM-CI @ WM-ID @ S" null" WS-SEND-RESULT-OK EXIT
  THEN

  WM-CI @ WM-ID @ S" null" WS-SEND-RESULT-OK ;

\ ---- Parse Incoming WebSocket Frames for Connection ci ----
VARIABLE WF-CI  VARIABLE WF-BUF  VARIABLE WF-LEN
VARIABLE WF-OP  VARIABLE WF-MSK  VARIABLE WF-PLEN  VARIABLE WF-HDR
VARIABLE WF-TOT
16384 BUFFER: WF-PAY-BUF

: WS-PARSE-RX ( ci -- )
  WF-CI !
  BEGIN
    WF-CI @ CONN-TYPE@ CT-WS-AUTH < IF EXIT THEN
    WF-CI @ CONN-RXL@ WF-LEN !
    WF-LEN @ 2 < IF EXIT THEN
    WF-CI @ CONN-RXB WF-BUF !
    WF-BUF @ C@ 15 AND WF-OP !
    WF-BUF @ 1+ C@ DUP 128 AND 0<> WF-MSK !
    127 AND WF-PLEN !
    2 WF-HDR !
    WF-PLEN @ 126 = IF
      WF-LEN @ 4 < IF EXIT THEN
      WF-BUF @ 2 + C@ 8 LSHIFT WF-BUF @ 3 + C@ OR WF-PLEN !
      4 WF-HDR !
    ELSE WF-PLEN @ 127 = IF
      WF-LEN @ 10 < IF EXIT THEN
      \ 64-bit length (use lower 32 bits)
      WF-BUF @ 6 + C@ 24 LSHIFT WF-BUF @ 7 + C@ 16 LSHIFT OR
      WF-BUF @ 8 + C@ 8 LSHIFT OR WF-BUF @ 9 + C@ OR WF-PLEN !
      10 WF-HDR !
    THEN THEN
    WF-MSK @ IF 4 WF-HDR +! THEN
    WF-HDR @ WF-PLEN @ + WF-TOT !
    WF-TOT @ CONN-RX-CAP > IF WF-CI @ CONN-CLOSE EXIT THEN
    WF-TOT @ WF-LEN @ > IF EXIT THEN  \ wait for rest of frame

    \ Copy and unmask payload into WF-PAY-BUF
    WF-PLEN @ 16383 MIN >R
    R@ 0 ?DO
      WF-BUF @ WF-HDR @ + I + C@
      WF-MSK @ IF
        WF-BUF @ WF-HDR @ 4 - + I 3 AND + C@ XOR
      THEN
      WF-PAY-BUF I + C!
    LOOP
    \ Shift remaining rx bytes BEFORE handling message (safe for re-entry/close)
    WF-LEN @ WF-TOT @ - DUP WF-CI @ CONN-RXL!
    DUP 0> IF
      WF-BUF @ WF-TOT @ + WF-BUF @ ROT CMOVE
    ELSE DROP THEN

    R> ( plen )
    WF-OP @ 1 = IF  \ text frame
      WF-CI @ WF-PAY-BUF ROT WS-HANDLE-MSG
    ELSE WF-OP @ 8 = IF  \ close frame
      DROP WF-CI @ CONN-CLOSE EXIT
    ELSE WF-OP @ 9 = IF  \ ping -> pong
      WF-CI @ 10 WF-PAY-BUF ROT WS-SEND-FRAME
    ELSE DROP THEN THEN THEN
  AGAIN ;

\ ---- HTTP/1.1 Response Helpers ----
: HTTP-STATUS-TEXT ( code -- a u )
  DUP 200 = IF DROP S" OK" EXIT THEN
  DUP 201 = IF DROP S" Created" EXIT THEN
  DUP 400 = IF DROP S" Bad Request" EXIT THEN
  DUP 401 = IF DROP S" Unauthorized" EXIT THEN
  DUP 404 = IF DROP S" Not Found" EXIT THEN
  DUP 405 = IF DROP S" Method Not Allowed" EXIT THEN
  DROP S" Error" ;

VARIABLE HR-CI  VARIABLE HR-BA  VARIABLE HR-BL  VARIABLE HR-CODE
: HTTP-SEND-JSON ( ci code body blen -- )
  HR-BL ! HR-BA ! HR-CODE ! HR-CI !
  SB-TMP4 SB-RESET
  S" HTTP/1.1 " SB-TMP4 SB-S
  HR-CODE @ SB-TMP4 SB-INT
  BL SB-TMP4 SB-C
  HR-CODE @ HTTP-STATUS-TEXT SB-TMP4 SB-S
  13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Content-Type: application/json" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Content-Length: " SB-TMP4 SB-S HR-BL @ SB-TMP4 SB-INT 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Connection: keep-alive" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  HR-CI @ CONN-FD@ SB-TMP4 SB-STR SYS-WRITE 0< IF HR-CI @ CONN-CLOSE EXIT THEN
  HR-BL @ 0> IF
    HR-CI @ CONN-FD@ HR-BA @ HR-BL @ SYS-WRITE 0< IF HR-CI @ CONN-CLOSE EXIT THEN
  THEN ;

: HTTP-SEND-CORS-JSON ( ci code body blen -- )
  HR-BL ! HR-BA ! HR-CODE ! HR-CI !
  SB-TMP4 SB-RESET
  S" HTTP/1.1 " SB-TMP4 SB-S
  HR-CODE @ SB-TMP4 SB-INT
  BL SB-TMP4 SB-C
  HR-CODE @ HTTP-STATUS-TEXT SB-TMP4 SB-S
  13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Content-Type: application/json" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Access-Control-Allow-Origin: *" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Access-Control-Allow-Headers: Authorization, Content-Type" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Access-Control-Allow-Methods: GET, POST, OPTIONS" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Content-Length: " SB-TMP4 SB-S HR-BL @ SB-TMP4 SB-INT 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  S" Connection: keep-alive" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
  HR-CI @ CONN-FD@ SB-TMP4 SB-STR SYS-WRITE 0< IF HR-CI @ CONN-CLOSE EXIT THEN
  HR-BL @ 0> IF
    HR-CI @ CONN-FD@ HR-BA @ HR-BL @ SYS-WRITE 0< IF HR-CI @ CONN-CLOSE EXIT THEN
  THEN ;

\ ---- Advanceable Oracle Clock Endpoint ----
VARIABLE CLK-END-NS  VARIABLE CLK-CUR-NS  VARIABLE CLK-NEXT-NS
VARIABLE CLK-HAS-PAT VARIABLE CLK-HAS-TIME VARIABLE CLK-CUR-SOD VARIABLE CLK-BEST-DT
VARIABLE CLK-ITERS
: ORACLE-ADVANCE-NS ( delta-ns -- )
  DUP 0<= IF DROP EXIT THEN
  SYS-NOW-NS + CLK-END-NS !
  0 CLK-ITERS !
  BEGIN
    SYS-NOW-NS CLK-CUR-NS !
    CLK-CUR-NS @ CLK-END-NS @ <
  WHILE
    1 CLK-ITERS +!
    CLK-END-NS @ CLK-NEXT-NS !
    \ Check earliest pending hold timer
    ENG-MAX-HOLDS 0 DO
      I HLD-BASE @ 0<> IF
        I HLD-BASE 16 + @ DUP CLK-CUR-NS @ > OVER CLK-NEXT-NS @ < AND IF
          CLK-NEXT-NS !
        ELSE DROP THEN
      THEN
    LOOP
    \ Check earliest pending task delay/wait timeout
    ENG-MAX-TASKS 0 DO
      I TK-BASE @ 0<> IF
        I TK-BASE 8 + @ 0<> I TK-BASE 16 + @ 0<> OR IF
          I TK-BASE 88 + @ DUP CLK-CUR-NS @ > OVER CLK-NEXT-NS @ < AND IF
            CLK-NEXT-NS !
          ELSE DROP THEN
        THEN
      THEN
    LOOP
    \ Check wall-clock triggers: TRIG_TIME_PATTERN(4) steps 1s (capped), TRIG_TIME(3) jumps directly!
    FALSE CLK-HAS-PAT !  FALSE CLK-HAS-TIME !
    ENG-N-TRIGS @ 0 ?DO
      I ET-BASE 8 + @ DUP 4 = IF DROP TRUE CLK-HAS-PAT !
      ELSE 3 = IF TRUE CLK-HAS-TIME ! THEN THEN
    LOOP
    CLK-HAS-PAT @ CLK-ITERS @ 4000 < AND IF
      CLK-CUR-NS @ 1000000000 / 1+ 1000000000 *
      DUP CLK-NEXT-NS @ < IF CLK-NEXT-NS ! ELSE DROP THEN
    ELSE CLK-HAS-TIME @ CLK-ITERS @ 2000 < AND IF
      CLK-CUR-NS @ ENG-WALL-HMS DROP ( hh mm ss )
      SWAP 60 * + SWAP 3600 * + CLK-CUR-SOD !
      86400 CLK-BEST-DT !
      ENG-N-TRIGS @ 0 ?DO
        I ET-BASE 8 + @ 3 = IF
          I ET-BASE 48 + @ CLK-CUR-SOD @ -
          DUP 0<= IF 86400 + THEN
          DUP CLK-BEST-DT @ < IF CLK-BEST-DT ! ELSE DROP THEN
        THEN
      LOOP
      CLK-CUR-NS @ 1000000000 / CLK-BEST-DT @ + 1000000000 *
      DUP CLK-CUR-NS @ > OVER CLK-NEXT-NS @ < AND IF CLK-NEXT-NS ! ELSE DROP THEN
    THEN THEN
    CLK-NEXT-NS @ CLK-CUR-NS @ - DUP 0<= IF DROP 1 THEN
    SYS-CLOCK-ADV DROP
    ENG-TICK
  REPEAT ;

\ ---- HTTP Request Router ----
VARIABLE HQ-CI
VARIABLE HQ-METH-A  VARIABLE HQ-METH-L
VARIABLE HQ-PATH-A  VARIABLE HQ-PATH-L
VARIABLE HQ-HDR-A   VARIABLE HQ-HDR-L
VARIABLE HQ-BODY-A  VARIABLE HQ-BODY-L
VARIABLE HQ-AUTH-OK
256 BUFFER: HQ-WS-KEY   VARIABLE HQ-WS-KL
64  BUFFER: HQ-WS-ACC
264 BUFFER: HQ-ST-BUF   VARIABLE HQ-ST-L
128 BUFFER: HQ-DOM-BUF  VARIABLE HQ-DOM-L
128 BUFFER: HQ-SVC-BUF  VARIABLE HQ-SVC-L
32  BUFFER: HQ-CID-BUF

\ Find HTTP header value (case-insensitive header name)
VARIABLE HH-NA  VARIABLE HH-NL  VARIABLE HH-P  VARIABLE HH-L
VARIABLE HH-LA  VARIABLE HH-LL
: HTTP-FIND-HEADER ( hdrs hlen name nlen -- va vl found )
  HH-NL ! HH-NA ! HH-L ! HH-P !
  BEGIN HH-L @ 0> WHILE
    HH-P @ HH-L @ CH-LF STR-FIND-CH DUP 0< IF
      DROP HH-P @ HH-LA ! HH-L @ HH-LL ! 0 HH-L !
    ELSE
      DUP HH-LL ! HH-P @ HH-LA !
      1+ DUP HH-P +! NEGATE HH-L +!
    THEN
    HH-LL @ 0> IF HH-LA @ HH-LL @ 1- + C@ CH-CR = IF -1 HH-LL +! THEN THEN
    HH-LA @ HH-LL @ [CHAR] : STR-FIND-CH DUP 0> IF
      >R HH-LA @ R@ HH-NA @ HH-NL @ STR-CI= IF
        HH-LA @ HH-LL @ R> 1+ STR-ADV STR-TRIM TRUE EXIT
      THEN R> DROP
    ELSE DROP THEN
  REPEAT
  0 0 FALSE ;

: HTTP-CHECK-AUTH ( -- ok )
  CFG-TOKEN-L @ 0= IF TRUE EXIT THEN
  HQ-HDR-A @ HQ-HDR-L @ S" Authorization" HTTP-FIND-HEADER 0= IF 2DROP FALSE EXIT THEN
  2DUP S" Bearer " PREFIX-CI? 0= IF 2DROP FALSE EXIT THEN
  7 STR-ADV STR-TRIM CFG-TOKEN CFG-TOKEN-L @ STR= ;

: HTTP-ROUTE ( ci -- )
  HQ-CI !
  \ WebSocket Upgrade on /api/websocket?
  HQ-PATH-A @ HQ-PATH-L @ S" /api/websocket" STR= IF
    HQ-HDR-A @ HQ-HDR-L @ S" Sec-WebSocket-Key" HTTP-FIND-HEADER IF
      HQ-WS-ACC 64 SYS-WS-ACCEPT
      SB-TMP4 SB-RESET
      S" HTTP/1.1 101 Switching Protocols" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
      S" Upgrade: websocket" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
      S" Connection: Upgrade" SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
      S" Sec-WebSocket-Accept: " SB-TMP4 SB-S HQ-WS-ACC SWAP SB-TMP4 SB-S 13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
      13 SB-TMP4 SB-C 10 SB-TMP4 SB-C
      HQ-CI @ CONN-FD@ SB-TMP4 SB-STR SYS-WRITE DROP
      CT-WS-AUTH HQ-CI @ CONN-TYPE!
      \ Send auth_required immediately!
      SB-WS-OUT SB-RESET
      S" {" SB-WS-OUT SB-S
      S" type" S" auth_required" SB-WS-OUT SB-KV-STR
      [CHAR] , SB-WS-OUT SB-C
      S" ha_version" S" 2026.12.2" SB-WS-OUT SB-KV-STR
      S" }" SB-WS-OUT SB-S
      HQ-CI @ SB-WS-OUT SB-STR WS-SEND-TEXT
      EXIT
    ELSE 2DROP THEN
  THEN

  \ CORS preflight for Browser WASM Studio -> POST /api/rom
  HQ-METH-A @ HQ-METH-L @ S" OPTIONS" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/rom" STR= AND IF
    HQ-CI @ 204 S" " HTTP-SEND-CORS-JSON EXIT
  THEN

  \ Auth check for all REST /api/* routes
  HTTP-CHECK-AUTH 0= IF
    SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" 401: Unauthorized" SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
    HQ-CI @ 401 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
  THEN

  \ GET /api/
  HQ-METH-A @ HQ-METH-L @ S" GET" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/" STR= AND IF
    SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" API running." SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
    HQ-CI @ 200 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
  THEN

  \ GET /api/config
  HQ-METH-A @ HQ-METH-L @ S" GET" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/config" STR= AND IF
    SB-HTTP-OUT SB-RESET SB-HTTP-OUT BUILD-CONFIG-JSON
    HQ-CI @ 200 SB-HTTP-OUT SB-STR HTTP-SEND-JSON EXIT
  THEN

  \ GET /api/forth/stats — Forth kernel & hub introspection!
  HQ-METH-A @ HQ-METH-L @ S" GET" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/forth/stats" STR= AND IF
    SYS-FORTH-STATS ( words code_cells ram_bytes )
    SB-HTTP-OUT SB-RESET S" {" SB-HTTP-OUT SB-S
    S" ram_bytes" ROT SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" code_cells" ROT SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" words" ROT SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" entities" ENT-COUNT SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" rom_bytes" ENG-ROM-LEN @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" automations" ENG-N-AUTOS @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" triggers" ENG-N-TRIGS @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" devices" ENG-N-DEVS @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" helpers" ENG-N-HLPS @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" dst_entries" ENG-N-DST @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
    S" runtime_only" ENG-RUNTIME-ONLY @ 0<> SB-HTTP-OUT SB-KV-BOOL
    S" }" SB-HTTP-OUT SB-S
    HQ-CI @ 200 SB-HTTP-OUT SB-STR HTTP-SEND-CORS-JSON EXIT
  THEN

  \ POST /api/rom — Atomic Config-Time MFB1+CFG2 runtime bundle hot-swap (preserves live states!)
  HQ-METH-A @ HQ-METH-L @ S" POST" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/rom" STR= AND IF
    HQ-BODY-A @ HQ-BODY-L @ ENG-SWAP-ROM IF
      SB-HTTP-OUT SB-RESET S" {" SB-HTTP-OUT SB-S
      S" ok" TRUE SB-HTTP-OUT SB-KV-BOOL [CHAR] , SB-HTTP-OUT SB-C
      S" rom_bytes" ENG-ROM-LEN @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
      S" automations" ENG-N-AUTOS @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
      S" triggers" ENG-N-TRIGS @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
      S" devices" ENG-N-DEVS @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
      S" helpers" ENG-N-HLPS @ SB-HTTP-OUT SB-KV-INT [CHAR] , SB-HTTP-OUT SB-C
      S" dst_entries" ENG-N-DST @ SB-HTTP-OUT SB-KV-INT
      S" }" SB-HTTP-OUT SB-S
      HQ-CI @ 200 SB-HTTP-OUT SB-STR HTTP-SEND-CORS-JSON EXIT
    THEN
    SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S
    S" ok" FALSE SB-TMP2 SB-KV-BOOL [CHAR] , SB-TMP2 SB-C
    S" error" S" invalid MFB1/CFG2 bundle" SB-TMP2 SB-KV-STR
    S" }" SB-TMP2 SB-S
    HQ-CI @ 400 SB-TMP2 SB-STR HTTP-SEND-CORS-JSON EXIT
  THEN

  \ GET /api/states
  HQ-METH-A @ HQ-METH-L @ S" GET" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/states" STR= AND IF
    SB-HTTP-OUT SB-RESET SB-HTTP-OUT ENT-SERIALIZE-ALL
    HQ-CI @ 200 SB-HTTP-OUT SB-STR HTTP-SEND-JSON EXIT
  THEN

  \ /api/states/<eid> (GET / POST / DELETE)
  HQ-PATH-A @ HQ-PATH-L @ S" /api/states/" PREFIX? IF
    HQ-PATH-A @ HQ-PATH-L @ 12 STR-ADV ( eid el )
    HQ-METH-A @ HQ-METH-L @ S" GET" STR= IF
      ENT-FIND DUP 0>= IF
        SB-HTTP-OUT SB-RESET SB-HTTP-OUT ENT-SERIALIZE
        HQ-CI @ 200 SB-HTTP-OUT SB-STR HTTP-SEND-JSON EXIT
      THEN
      DROP
      SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" Entity not found." SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
      HQ-CI @ 404 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
    THEN
    HQ-METH-A @ HQ-METH-L @ S" DELETE" STR= IF
      0 0 ENT-REMOVE IF
        SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" Entity removed." SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
        HQ-CI @ 200 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
      THEN
      SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" Entity not found." SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
      HQ-CI @ 404 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
    THEN
    HQ-METH-A @ HQ-METH-L @ S" POST" STR= IF
      2DUP VALID-ENTITY-ID? 0= IF
        2DROP
        SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" Invalid entity ID specified." SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
        HQ-CI @ 400 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
      THEN
      HQ-BODY-A @ HQ-BODY-L @ J-KIND JK-OBJ <> IF
        2DROP
        SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" State data should be a JSON object." SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
        HQ-CI @ 400 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
      THEN
      \ Extract "state" (must be string/scalar and <= 255 bytes!)
      HQ-BODY-A @ HQ-BODY-L @ S" state" J-GET
      DUP JK-STR = IF
        DROP HQ-ST-BUF 260 J-UNESC HQ-ST-L !
      ELSE DUP JK-NUM = IF
        DROP 260 MIN DUP HQ-ST-L ! HQ-ST-BUF SWAP CMOVE
      ELSE DUP JK-BOOL = IF
        DROP S" true" STR= IF S" True" ELSE S" False" THEN
        DUP HQ-ST-L ! HQ-ST-BUF SWAP CMOVE
      ELSE
        DROP 2DROP 2DROP
        SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" No state specified." SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
        HQ-CI @ 400 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
      THEN THEN THEN
      HQ-ST-L @ 255 > IF
        2DROP
        SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" Invalid state specified." SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
        HQ-CI @ 400 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
      THEN
      \ Extract optional "attributes" object (default "{}")
      HQ-BODY-A @ HQ-BODY-L @ S" attributes" J-GET
      DUP JK-OBJ = IF DROP ELSE DROP 2DROP S" {}" THEN
      \ Set entity with HA-USER-ID
      ES-RESET-CTX
      ES-AT-L ! ES-AT-A !
      ES-ID-L ! ES-ID-A !
      HQ-ST-BUF HQ-ST-L @ ES-ST-L ! ES-ST-A !
      HA-USER-ID ES-UID-L ! ES-UID-A !
      ENT-COMMIT ( idx created? changed? )
      DROP >R
      SB-HTTP-OUT SB-RESET SB-HTTP-OUT ENT-SERIALIZE
      HQ-CI @ R> IF 201 ELSE 200 THEN SB-HTTP-OUT SB-STR HTTP-SEND-JSON EXIT
    THEN
    2DROP
    HQ-CI @ 405 S" " HTTP-SEND-JSON EXIT
  THEN

  \ POST /api/services/<domain>/<service>
  HQ-METH-A @ HQ-METH-L @ S" POST" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/services/" PREFIX? AND IF
    HQ-PATH-A @ HQ-PATH-L @ 14 STR-ADV
    2DUP [CHAR] / STR-FIND-CH DUP 0<= IF
      DROP 2DROP HQ-CI @ 404 S" []" HTTP-SEND-JSON EXIT
    THEN
    >R OVER R@ 127 MIN DUP HQ-DOM-L ! HQ-DOM-BUF SWAP CMOVE
    R> 1+ STR-ADV 127 MIN DUP HQ-SVC-L ! HQ-SVC-BUF SWAP CMOVE
    200 SVC-ERR-CODE !
    SVC-BEGIN-TRACK
    HQ-DOM-BUF HQ-DOM-L @ HQ-SVC-BUF HQ-SVC-L @
    HQ-BODY-L @ 0> IF HQ-BODY-A @ HQ-BODY-L @ ELSE S" {}" THEN
    HA-USER-ID 0 0 SVC-CALL DROP
    SB-HTTP-OUT SB-RESET SB-HTTP-OUT SVC-END-TRACK
    SVC-ERR-CODE @ 200 <> IF
      HQ-CI @ SVC-ERR-CODE @ S" 400: Bad Request" HTTP-SEND-JSON EXIT
    THEN
    HQ-CI @ 200 SB-HTTP-OUT SB-STR HTTP-SEND-JSON EXIT
  THEN

  \ POST /api/events/<event_type>
  HQ-METH-A @ HQ-METH-L @ S" POST" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/events/" PREFIX? AND IF
    HQ-PATH-A @ HQ-PATH-L @ 12 STR-ADV ( etype el )
    HQ-CID-BUF SYS-RAND-ULID DROP
    2DUP
    HQ-BODY-L @ 0> IF HQ-BODY-A @ HQ-BODY-L @ ELSE S" {}" THEN
    HQ-CID-BUF 26 0 0 HA-USER-ID S" REMOTE" EMIT-BUS-EVENT-ORIG
    2DUP ENG-ON-EVENT
    SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" SB-TMP2 SB-JSTR S" :" SB-TMP2 SB-S
    SB-TMP3 SB-RESET S" Event " SB-TMP3 SB-S SB-TMP3 SB-S S"  fired." SB-TMP3 SB-S
    SB-TMP3 SB-STR SB-TMP2 SB-JSTR S" }" SB-TMP2 SB-S
    HQ-CI @ 200 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
  THEN

  \ POST /api/oracle_clock/advance
  HQ-METH-A @ HQ-METH-L @ S" POST" STR= HQ-PATH-A @ HQ-PATH-L @ S" /api/oracle_clock/advance" STR= AND IF
    SYS-CLOCK-ADV? 0= IF
      HQ-CI @ 404 S" {}" HTTP-SEND-JSON EXIT
    THEN
    HQ-BODY-A @ HQ-BODY-L @ S" seconds" SCRATCH-C 64 J-GET-SCALAR 0= IF
      DROP HQ-CI @ 400 S" {}" HTTP-SEND-JSON EXIT
    THEN
    SCRATCH-C SWAP SYS-F64-PARSE 0= IF
      DROP HQ-CI @ 400 S" {}" HTTP-SEND-JSON EXIT
    THEN
    1000000 * ORACLE-ADVANCE-NS
    SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" now_ns" SYS-NOW-NS SB-TMP2 SB-KV-INT S" }" SB-TMP2 SB-S
    HQ-CI @ 200 SB-TMP2 SB-STR HTTP-SEND-JSON EXIT
  THEN

  SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S S" message" S" 404: Not Found" SB-TMP2 SB-KV-STR S" }" SB-TMP2 SB-S
  HQ-CI @ 404 SB-TMP2 SB-STR HTTP-SEND-JSON ;

\ ---- Parse HTTP/1.1 Request(s) from Connection rx_buf ----
VARIABLE HP-CI  VARIABLE HP-BUF  VARIABLE HP-LEN  VARIABLE HP-HDR-END
VARIABLE HP-CLEN VARIABLE HP-TOT
CREATE CRLFCRLF 13 C, 10 C, 13 C, 10 C,

: HTTP-PARSE-RX ( ci -- )
  HP-CI !
  BEGIN
    HP-CI @ CONN-TYPE@ CT-HTTP <> IF EXIT THEN
    HP-CI @ CONN-RXL@ HP-LEN !
    HP-LEN @ 4 < IF EXIT THEN
    HP-CI @ CONN-RXB HP-BUF !
    HP-BUF @ HP-LEN @ CRLFCRLF 4 SEARCH 0= IF 2DROP EXIT THEN
    DROP HP-BUF @ - HP-HDR-END !

    \ Parse request line: METHOD SP PATH SP HTTP/1.1\r\n
    HP-BUF @ HP-HDR-END @ CH-LF STR-FIND-CH DUP 0<= IF DROP HP-HDR-END @ THEN
    ( reqline_len )
    HP-BUF @ OVER BL STR-FIND-CH DUP 0<= IF 2DROP DROP HP-CI @ CONN-CLOSE EXIT THEN
    DUP HQ-METH-L !  HP-BUF @ HQ-METH-A !
    ( rl sp1 )
    1+ >R HP-BUF @ SWAP R> STR-ADV ( after-meth rem )
    2DUP BL STR-FIND-CH DUP 0<= IF DROP 2DROP HP-CI @ CONN-CLOSE EXIT THEN
    >R OVER R> ( path pl )
    \ Strip query string '?' if any
    2DUP [CHAR] ? STR-FIND-CH DUP 0>= IF NIP ELSE DROP THEN
    HQ-PATH-L ! HQ-PATH-A !
    2DROP

    \ Headers slice starts after first line
    HP-BUF @ HP-HDR-END @ HQ-HDR-L ! HQ-HDR-A !

    \ Check Content-Length header
    0 HP-CLEN !
    HQ-HDR-A @ HQ-HDR-L @ S" Content-Length" HTTP-FIND-HEADER IF
      PARSE-NUM IF 0 MAX HP-CLEN ! ELSE DROP THEN
    ELSE 2DROP THEN

    HP-HDR-END @ 4 + HP-CLEN @ + HP-TOT !
    HP-TOT @ CONN-RX-CAP > IF HP-CI @ CONN-CLOSE EXIT THEN
    HP-TOT @ HP-LEN @ > IF EXIT THEN  \ wait for full HTTP body

    HP-BUF @ HP-HDR-END @ 4 + + HQ-BODY-A !
    HP-CLEN @ HQ-BODY-L !

    HP-CI @ HTTP-ROUTE

    \ If upgraded to WS or closed, shift remaining bytes and handle WS if applicable
    HP-CI @ CONN-TYPE@ CT-FREE = IF EXIT THEN
    HP-LEN @ HP-TOT @ - DUP HP-CI @ CONN-RXL!
    DUP 0> IF
      HP-BUF @ HP-TOT @ + HP-BUF @ ROT CMOVE
    ELSE DROP THEN
    HP-CI @ CONN-TYPE@ CT-WS-AUTH >= IF
      HP-CI @ WS-PARSE-RX EXIT
    THEN
  AGAIN ;

: CONN-ON-READABLE ( ci -- )
  >R
  CONN-RX-CAP R@ CONN-RXL@ - DUP 0<= IF DROP R> CONN-CLOSE EXIT THEN
  R@ CONN-FD@ R@ CONN-RXB R@ CONN-RXL@ + ROT SYS-READ
  DUP -2 = IF DROP R> DROP EXIT THEN
  DUP 0<= IF DROP R> CONN-CLOSE EXIT THEN
  R@ CONN-RXL@ + R@ CONN-RXL!
  R@ CONN-TYPE@ CT-HTTP = IF
    R> HTTP-PARSE-RX
  ELSE
    R> WS-PARSE-RX
  THEN ;
