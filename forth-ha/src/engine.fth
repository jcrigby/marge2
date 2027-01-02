\ forth-ha/src/engine.fth — Pure Forth MFB1 Bytecode Automation & Script Engine
\ Loads compiled MFB1 ROMs and executes the complete MFB1 ISA in Forth:
\ state/numeric/event/time/time_pattern triggers, for: hold timers, delay,
\ wait_for_trigger, CALL/RET scripts, trigger.id, variables, fixed-point math,
\ single/restart/queued/parallel modes, and automation_triggered WS events.

16384 CONSTANT ENG-ROM-CAP
ENG-ROM-CAP BUFFER: ENG-ROM
VARIABLE ENG-ROM-LEN   0 ENG-ROM-LEN !

512 CONSTANT ENG-MAX-STR
CREATE ENG-STR-OFF ENG-MAX-STR CELLS ALLOT
CREATE ENG-STR-LEN ENG-MAX-STR CELLS ALLOT
VARIABLE ENG-N-STR    0 ENG-N-STR !

64 CONSTANT ENG-MAX-AUTOS
\ Auto runtime table: stride 152 B per auto:
\   +0 id_str, +8 alias_str, +16 eid_str, +24 mode, +32 init, +40 max_runs,
\   +48 cond_pc, +56 act_pc, +64 enabled, +72 cur_runs, +80 q_runs, +88 q_tid,
\   +96 last_trig_len, +104 last_trig[48]
152 CONSTANT EA-STRIDE
ENG-MAX-AUTOS EA-STRIDE * BUFFER: EA-TABLE
VARIABLE ENG-N-AUTOS  0 ENG-N-AUTOS !

128 CONSTANT ENG-MAX-TRIGS
\ Trigger table: stride 80 B per trigger:
\   +0 auto_idx, +8 kind, +16 flags, +24 target_str, +32 from_str, +40 to_str,
\   +48 hold_ms, +56 above_u64, +64 below_u64, +72 trig_id_str
80 CONSTANT ET-STRIDE
ENG-MAX-TRIGS ET-STRIDE * BUFFER: ET-TABLE
VARIABLE ENG-N-TRIGS  0 ENG-N-TRIGS !

VARIABLE ENG-CODE-ADDR 0 ENG-CODE-ADDR !
VARIABLE ENG-CODE-LEN  0 ENG-CODE-LEN !

\ Cooperative Forth-in-Forth task table (16 concurrent tasks)
16 CONSTANT ENG-MAX-TASKS
\ Task layout (stride 512 B):
\   +0 active, +8 sleeping, +16 waiting, +24 wait_cont, +32 auto_idx, +40 pc,
\   +48 trig_id_str, +56 wait_eid_str, +64 wait_to_str, +72 sp, +80 rsp, +88 wake_ns,
\   +96 dstack[16] (128 B), +224 rstack[8] (64 B), +288 locals[8] (64 B),
\   +352 cid_len, +360 cid[32]
512 CONSTANT TK-STRIDE
ENG-MAX-TASKS TK-STRIDE * BUFFER: TK-TABLE

\ Pending `for:` hold timers (32 slots, stride 32 B: active, trig_idx, fire_ns, trig_id_str)
32 CONSTANT ENG-MAX-HOLDS
32 CONSTANT HLD-STRIDE
ENG-MAX-HOLDS HLD-STRIDE * BUFFER: HLD-TABLE

VARIABLE ENG-LAST-WALL-SEC  -1 ENG-LAST-WALL-SEC !

\ ---- Accessors ----
: EA-BASE ( i -- a ) EA-STRIDE * EA-TABLE + ;
: ET-BASE ( i -- a ) ET-STRIDE * ET-TABLE + ;
: TK-BASE ( i -- a ) TK-STRIDE * TK-TABLE + ;
: HLD-BASE ( i -- a ) HLD-STRIDE * HLD-TABLE + ;

: ROM-STR ( sid -- addr len )
  DUP 65535 = OVER ENG-N-STR @ >= OR OVER 0< OR IF DROP 0 0 EXIT THEN
  DUP CELLS ENG-STR-OFF + @ ENG-ROM +
  SWAP CELLS ENG-STR-LEN + @ ;

: ROM-U16 ( addr -- u16 ) W@ ;
: ROM-I16 ( addr -- i16 ) W@ DUP 32768 >= IF 65536 - THEN ;
: ROM-U32 ( addr -- u32 ) L@ ;
: ROM-I32 ( addr -- i32 ) L@ DUP 2147483648 >= IF 4294967296 - THEN ;

: MODE-NAME ( mode -- a u )
  DUP 1 = IF DROP S" restart" EXIT THEN
  DUP 2 = IF DROP S" queued" EXIT THEN
  DUP 3 = IF DROP S" parallel" EXIT THEN
  DROP S" single" ;

\ Per-script last_action buffer (64 bytes per entry, e.g. "delay 0:01:00")
ENG-MAX-AUTOS 64 * BUFFER: EA-LACT-BUF
CREATE EA-LACT-LEN ENG-MAX-AUTOS CELLS ALLOT
: EA-LACT-GET ( aidx -- a u ) DUP 64 * EA-LACT-BUF + SWAP CELLS EA-LACT-LEN + @ ;
: EA-LACT-SET ( a u aidx -- ) >R 63 MIN DUP R@ CELLS EA-LACT-LEN + ! R> 64 * EA-LACT-BUF + SWAP CMOVE ;
: EA-LACT-CLR ( aidx -- ) 0 SWAP CELLS EA-LACT-LEN + ! ;

\ Helper: true if EA entry is a script.* entity
: EA-IS-SCRIPT? ( aidx -- flag )
  EA-BASE 16 + @ ROM-STR S" script." PREFIX? ;

\ Sync automation.<slug> or script.<slug> entity state & attributes to entity store
VARIABLE SAE-I  VARIABLE SAE-SILENT  VARIABLE SAE-FORCE  VARIABLE SAE-SCR
VARIABLE SAE-CA  VARIABLE SAE-CL  VARIABLE SAE-PA  VARIABLE SAE-PL
VARIABLE SAE-UA  VARIABLE SAE-UL
: ENG-SYNC-AUTO-ENT-FULL ( aidx silent? cid cl pid pl uid ul -- )
  SAE-UL ! SAE-UA ! SAE-PL ! SAE-PA ! SAE-CL ! SAE-CA ! SAE-SILENT ! SAE-I !
  SAE-I @ EA-BASE 16 + @ ROM-STR
  DUP 0<= IF 2DROP EXIT THEN
  SAE-I @ EA-IS-SCRIPT? SAE-SCR !
  SB-TMP2 SB-RESET
  S" {" SB-TMP2 SB-S
  \ Automation has "id" attr; script does not
  SAE-SCR @ 0= IF
    SAE-I @ EA-BASE @ ROM-STR DUP 0> IF
      S" id" 2SWAP SB-TMP2 SB-KV-STR [CHAR] , SB-TMP2 SB-C
    ELSE 2DROP THEN
  THEN
  S" last_triggered" SB-TMP2 SB-JSTR [CHAR] : SB-TMP2 SB-C
  SAE-I @ EA-BASE 96 + @ DUP 0> IF
    SAE-I @ EA-BASE 104 + SWAP SB-TMP2 SB-JSTR
  ELSE DROP S" null" SB-TMP2 SB-S THEN
  [CHAR] , SB-TMP2 SB-C
  S" mode" SAE-I @ EA-BASE 24 + @ MODE-NAME SB-TMP2 SB-KV-STR
  [CHAR] , SB-TMP2 SB-C
  S" current" SAE-I @ EA-BASE 72 + @ SB-TMP2 SB-KV-INT
  SAE-I @ EA-BASE 24 + @ 2 >= IF
    [CHAR] , SB-TMP2 SB-C S" max" SAE-I @ EA-BASE 40 + @ SB-TMP2 SB-KV-INT
  THEN
  SAE-SCR @ IF
    SAE-I @ EA-LACT-GET DUP 0> IF
      [CHAR] , SB-TMP2 SB-C S" last_action" 2SWAP SB-TMP2 SB-KV-STR
    ELSE 2DROP THEN
  THEN
  SAE-I @ EA-BASE 8 + @ ROM-STR DUP 0> IF
    [CHAR] , SB-TMP2 SB-C S" friendly_name" 2SWAP SB-TMP2 SB-KV-STR
  ELSE 2DROP THEN
  S" }" SB-TMP2 SB-S
  ES-RESET-CTX
  SAE-SILENT @ ES-SILENT !
  SAE-FORCE @ ES-FORCE !  FALSE SAE-FORCE !
  SAE-CA @ ES-CID-A !  SAE-CL @ ES-CID-L !
  SAE-PA @ ES-PID-A !  SAE-PL @ ES-PID-L !
  SAE-UA @ ES-UID-A !  SAE-UL @ ES-UID-L !
  ES-ID-L ! ES-ID-A !
  SAE-SCR @ IF
    SAE-I @ EA-BASE 72 + @ 0> IF S" on" ELSE S" off" THEN
  ELSE
    SAE-I @ EA-BASE 64 + @ 0<> IF S" on" ELSE S" off" THEN
  THEN ES-ST-L ! ES-ST-A !
  SB-TMP2 SB-STR ES-AT-L ! ES-AT-A !
  ENT-COMMIT DROP DROP DROP ;

: ENG-SYNC-AUTO-ENT-CTX ( aidx silent? cid cl pid pl -- )
  0 0 ENG-SYNC-AUTO-ENT-FULL ;

: ENG-SYNC-AUTO-ENT ( aidx silent? -- )
  0 0 0 0 0 0 ENG-SYNC-AUTO-ENT-FULL ;

\ ---- CFG2 Config-Time Runtime Bundle state (zero YAML/Jinja/TZDB on device) ----
ENG-ROM-CAP BUFFER: ENG-ROM-BAK
VARIABLE ENG-ROM-BAK-LEN  0 ENG-ROM-BAK-LEN !
VARIABLE ENG-N-DEVS       0 ENG-N-DEVS !
VARIABLE ENG-N-HLPS       0 ENG-N-HLPS !
VARIABLE ENG-N-DST        0 ENG-N-DST !
VARIABLE ENG-RUNTIME-ONLY FALSE ENG-RUNTIME-ONLY !

64 CONSTANT ENG-MAX-DST
CREATE ENG-DST-TS  ENG-MAX-DST CELLS ALLOT
CREATE ENG-DST-OFF ENG-MAX-DST CELLS ALLOT

VARIABLE TZO-SEC  VARIABLE TZO-RES
: ENG-TZ-OFFSET ( utc-sec -- offset-sec )
  TZO-SEC !
  ENG-N-DST @ 0<= IF 0 EXIT THEN
  ENG-DST-OFF @ TZO-RES !
  ENG-N-DST @ 0 ?DO
    TZO-SEC @ ENG-DST-TS I CELLS + @ >= IF
      ENG-DST-OFF I CELLS + @ TZO-RES !
    THEN
  LOOP
  TZO-RES @ ;

VARIABLE WH-LSEC  VARIABLE WH-REM  VARIABLE WH-DAYS  VARIABLE WH-WD
: ENG-WALL-HMS ( ns -- hh mm ss wd )
  ENG-N-DST @ 0<= IF SYS-WALL-HMS EXIT THEN
  1000000000 / DUP ENG-TZ-OFFSET + WH-LSEC !
  WH-LSEC @ 86400 MOD DUP 0< IF 86400 + THEN WH-REM !
  WH-LSEC @ WH-REM @ - 86400 / WH-DAYS !
  WH-DAYS @ 3 + 7 MOD DUP 0< IF 7 + THEN WH-WD !
  WH-REM @ 3600 /
  WH-REM @ 3600 MOD 60 /
  WH-REM @ 60 MOD
  WH-WD @ ;

\ ---- Load CFG2 trailer (pre-normalized devices, helpers, 10-yr DST table) ----
VARIABLE LR-OFF  VARIABLE LR-FLG  VARIABLE LR-TLEN  VARIABLE LR-SB  VARIABLE LR-PTR
VARIABLE LR-BOOT?  TRUE LR-BOOT? !
VARIABLE C2-OFF  VARIABLE C2-P  VARIABLE C2-ND  VARIABLE C2-NH  VARIABLE C2-NZ
VARIABLE C2-MD   VARIABLE C2-FLG VARIABLE C2-DOM VARIABLE C2-KIND VARIABLE C2-HFLG
VARIABLE C2-FIRST
64 BUFFER: C2-NUM-BUF

: C2-ATTR-COMMA ( -- )
  C2-FIRST @ IF FALSE C2-FIRST ! ELSE [CHAR] , SB-TMP2 SB-C THEN ;

: C2-LOAD-ONE-DEV ( ptr -- )
  C2-P !
  C2-P @ 0 + ROM-U16 ROM-STR DUP 0<= IF 2DROP EXIT THEN
  2DUP MD-FIND-EID DUP 0< IF
    DROP MD-ALLOC DUP 0< IF DROP 2DROP EXIT THEN
  THEN
  C2-MD !
  \ Clear descriptor fields cleanly and set identity
  C2-MD @ MD-BASE MD-STRIDE ERASE
  TRUE C2-MD @ MD-USED!
  C2-MD @ MD-EID!
  C2-P @ 2 + C@ C2-DOM !
  C2-DOM @ C2-MD @ MD-DOM!
  C2-P @ 34 + C@ C2-MD @ MD-QOS!

  \ Map CFG2 device flags -> MD flags
  0 C2-FLG !
  C2-P @ 3 + C@
  DUP 1 AND 0<> IF C2-FLG @ DF-OPTIMISTIC OR C2-FLG ! THEN
  DUP 2 AND 0<> IF C2-FLG @ DF-RETAIN-CMD OR C2-FLG ! THEN
  DUP 4 AND 0<> IF C2-FLG @ DF-HAS-AVAIL OR C2-FLG ! THEN
  DUP 8 AND 0<> IF C2-FLG @ DF-NUM-SENSOR OR C2-FLG ! THEN
  DUP 16 AND 0<> IF C2-FLG @ DF-LIGHT-JSON OR C2-FLG ! THEN
  64 AND 0<> IF C2-FLG @ DF-DATE-CLS OR C2-FLG ! THEN
  C2-FLG @ DF-HAS-AVAIL AND 0= IF C2-FLG @ DF-IS-AVAIL OR C2-FLG ! THEN
  C2-FLG @ C2-MD @ MD-FLG!

  \ Pre-expanded topics & payloads (zero ~ expansion or abbreviation lookup!)
  C2-P @ 4 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-STOP! ELSE 2DROP THEN
  C2-P @ 6 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-CTOP! ELSE 2DROP THEN
  C2-P @ 8 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-ATOP! ELSE 2DROP THEN
  C2-P @ 10 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-PON! ELSE 2DROP THEN
  C2-P @ 12 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-POFF! ELSE 2DROP THEN
  C2-DOM @ DOM-COVER = IF
    C2-P @ 10 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-POPEN! ELSE 2DROP THEN
    C2-P @ 12 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-PCLS! ELSE 2DROP THEN
    S" STOP" C2-MD @ MD-PSTOP!
  THEN
  C2-P @ 38 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-STON! ELSE 2DROP THEN
  C2-P @ 40 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-STOFF! ELSE 2DROP THEN
  C2-P @ 14 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-PAV! ELSE 2DROP THEN
  C2-P @ 16 + ROM-U16 ROM-STR DUP 0> IF C2-MD @ MD-PNAV! ELSE 2DROP THEN

  \ Pre-extracted value_template (bare dot path OR verbatim {{ ... }})
  C2-P @ 18 + ROM-U16 ROM-STR DUP 0> IF
    2DUP S" {{" PREFIX? IF
      C2-MD @ MD-VTPL!
    ELSE
      SB-TMP3 SB-RESET
      S" {{ value_json." SB-TMP3 SB-S
      SB-TMP3 SB-S
      S"  }}" SB-TMP3 SB-S
      SB-TMP3 SB-STR C2-MD @ MD-VTPL!
    THEN
  ELSE 2DROP THEN

  \ Pre-built canonical HA entity attributes JSON straight from Config Time!
  C2-P @ 36 + ROM-U16 ROM-STR DUP 0> IF
    C2-MD @ MD-ATTRS!
  ELSE
    2DROP S" {}" C2-MD @ MD-ATTRS!
  THEN

  \ Seed entity if not present; on restart, HA restores optimistic switch unknown -> off
  C2-MD @ MD-EID ENT-FIND DUP 0< IF
    DROP
    ES-RESET-CTX
    LR-BOOT? @ ES-SILENT !
    C2-MD @ MD-EID ES-ID-L ! ES-ID-A !
    C2-FLG @ DF-HAS-AVAIL AND 0<> IF S" unavailable" ELSE S" unknown" THEN
    ES-ST-L ! ES-ST-A !
    C2-MD @ MD-ATTRS ES-AT-L ! ES-AT-A !
    ENT-COMMIT DROP DROP DROP
  ELSE
    DUP ENT-REST@ IF
      FALSE OVER ENT-REST!
      C2-FLG @ DF-OPTIMISTIC AND 0<> C2-DOM @ DOM-SWITCH = AND IF
        DUP ENT-ST-GET S" unknown" STR= IF
          DROP
          ES-RESET-CTX
          LR-BOOT? @ ES-SILENT !
          C2-MD @ MD-EID ES-ID-L ! ES-ID-A !
          S" off" ES-ST-L ! ES-ST-A !
          C2-MD @ MD-ATTRS ES-AT-L ! ES-AT-A !
          ENT-COMMIT DROP DROP DROP
          EXIT
        THEN
      THEN
    THEN
    DROP
  THEN ;

: C2-LOAD-ONE-HELPER ( ptr -- )
  C2-P !
  C2-P @ 0 + ROM-U16 ROM-STR DUP 0<= IF 2DROP EXIT THEN
  SB-TMP1 SB-RESET SB-TMP1 SB-S
  C2-P @ 2 + C@ C2-KIND !
  C2-P @ 3 + C@ C2-HFLG !

  \ Build HA-compatible attributes JSON per helper kind
  SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S
  C2-KIND @ 1 = IF  \ input_boolean
    S" editable" FALSE SB-TMP2 SB-KV-BOOL
  ELSE C2-KIND @ 2 = IF  \ input_number
    C2-HFLG @ 1 AND 0<> IF
      S" initial" C2-P @ 8 + ROM-U16 ROM-STR SB-TMP2 SB-KV-RAW
    ELSE
      S" initial" S" null" SB-TMP2 SB-KV-RAW
    THEN
    [CHAR] , SB-TMP2 SB-C S" editable" FALSE SB-TMP2 SB-KV-BOOL
    [CHAR] , SB-TMP2 SB-C S" min" C2-P @ 16 + ROM-I32 TRUE C2-NUM-BUF 63 SYS-F64-FMT C2-NUM-BUF SWAP SB-TMP2 SB-KV-RAW
    [CHAR] , SB-TMP2 SB-C S" max" C2-P @ 20 + ROM-I32 TRUE C2-NUM-BUF 63 SYS-F64-FMT C2-NUM-BUF SWAP SB-TMP2 SB-KV-RAW
    [CHAR] , SB-TMP2 SB-C S" step" C2-P @ 24 + ROM-I32 TRUE C2-NUM-BUF 63 SYS-F64-FMT C2-NUM-BUF SWAP SB-TMP2 SB-KV-RAW
    C2-P @ 14 + ROM-U16 ROM-STR DUP 0> IF
      [CHAR] , SB-TMP2 SB-C S" mode" 2SWAP SB-TMP2 SB-KV-STR
    ELSE 2DROP THEN
    C2-P @ 12 + ROM-U16 ROM-STR DUP 0> IF
      [CHAR] , SB-TMP2 SB-C S" unit_of_measurement" 2SWAP SB-TMP2 SB-KV-STR
    ELSE 2DROP THEN
  ELSE C2-KIND @ 3 = IF  \ input_select
    S" options" C2-P @ 10 + ROM-U16 ROM-STR DUP 0<= IF 2DROP S" []" THEN SB-TMP2 SB-KV-RAW
    [CHAR] , SB-TMP2 SB-C S" editable" FALSE SB-TMP2 SB-KV-BOOL
  ELSE C2-KIND @ 4 = IF  \ input_text
    S" editable" FALSE SB-TMP2 SB-KV-BOOL
    [CHAR] , SB-TMP2 SB-C S" min" C2-P @ 16 + ROM-I32 1000 / SB-TMP2 SB-KV-INT
    [CHAR] , SB-TMP2 SB-C S" max" C2-P @ 20 + ROM-I32 1000 / SB-TMP2 SB-KV-INT
    [CHAR] , SB-TMP2 SB-C S" pattern" S" null" SB-TMP2 SB-KV-RAW
    [CHAR] , SB-TMP2 SB-C S" mode" C2-P @ 14 + ROM-U16 ROM-STR DUP 0<= IF 2DROP S" text" THEN SB-TMP2 SB-KV-STR
  ELSE  \ input_datetime (5)
    S" has_date" C2-HFLG @ 2 AND 0<> SB-TMP2 SB-KV-BOOL
    [CHAR] , SB-TMP2 SB-C S" has_time" C2-HFLG @ 4 AND 0<> SB-TMP2 SB-KV-BOOL
    [CHAR] , SB-TMP2 SB-C S" editable" FALSE SB-TMP2 SB-KV-BOOL
  THEN THEN THEN THEN

  C2-P @ 6 + ROM-U16 ROM-STR DUP 0> IF
    [CHAR] , SB-TMP2 SB-C S" icon" 2SWAP SB-TMP2 SB-KV-STR
  ELSE 2DROP THEN
  C2-P @ 4 + ROM-U16 ROM-STR DUP 0> IF
    [CHAR] , SB-TMP2 SB-C S" friendly_name" 2SWAP SB-TMP2 SB-KV-STR
  ELSE 2DROP THEN
  S" }" SB-TMP2 SB-S

  \ Preserve live state if entity already exists (e.g. during POST /api/rom hot swap!)
  SB-TMP1 SB-STR ENT-FIND DUP 0>= IF
    ENT-ST-GET SCRATCH-C SWAP 255 MIN DUP C2-FLG ! CMOVE
    ES-RESET-CTX
    LR-BOOT? @ ES-SILENT !
    SB-TMP1 SB-STR ES-ID-L ! ES-ID-A !
    SCRATCH-C C2-FLG @ ES-ST-L ! ES-ST-A !
    SB-TMP2 SB-STR ES-AT-L ! ES-AT-A !
    ENT-COMMIT DROP DROP DROP
    EXIT
  THEN DROP
  ES-RESET-CTX
  LR-BOOT? @ ES-SILENT !
  SB-TMP1 SB-STR ES-ID-L ! ES-ID-A !
  C2-P @ 8 + ROM-U16 ROM-STR ES-ST-L ! ES-ST-A !
  SB-TMP2 SB-STR ES-AT-L ! ES-AT-A !
  ENT-COMMIT DROP DROP DROP ;

: ENG-LOAD-CFG2 ( expected-off -- ok )
  C2-OFF !
  0 ENG-N-DEVS !  0 ENG-N-HLPS !  0 ENG-N-DST !
  LR-FLG @ 2 AND 0= IF TRUE EXIT THEN
  ENG-ROM 20 + ROM-U32 DUP C2-OFF @ <> IF DROP FALSE EXIT THEN DROP
  C2-OFF @ 12 + ENG-ROM-LEN @ > IF FALSE EXIT THEN
  ENG-ROM C2-OFF @ + 4 S" CFG2" STR= 0= IF FALSE EXIT THEN
  ENG-ROM C2-OFF @ + 4 + ROM-U16 C2-ND !
  ENG-ROM C2-OFF @ + 6 + ROM-U16 C2-NH !
  ENG-ROM C2-OFF @ + 8 + ROM-U16 C2-NZ !
  C2-NZ @ ENG-MAX-DST > IF FALSE EXIT THEN
  \ Verify total CFG2 byte length fits inside ENG-ROM-LEN
  12 C2-ND @ 42 * + C2-NH @ 28 * + C2-NZ @ 12 * +
  C2-OFF @ + ENG-ROM-LEN @ > IF FALSE EXIT THEN

  \ Load pre-normalized MQTT devices
  ENG-ROM C2-OFF @ + 12 +
  C2-ND @ 0 ?DO
    DUP C2-LOAD-ONE-DEV
    42 +
  LOOP

  \ Load pre-validated input_* helpers
  C2-NH @ 0 ?DO
    DUP C2-LOAD-ONE-HELPER
    28 +
  LOOP

  \ Load pre-computed 10-year DST transition table
  C2-NZ @ 0 ?DO
    DUP @       ENG-DST-TS  I CELLS + !
    DUP 8 + ROM-I32 ENG-DST-OFF I CELLS + !
    12 +
  LOOP
  DROP
  C2-ND @ ENG-N-DEVS !
  C2-NH @ ENG-N-HLPS !
  C2-NZ @ ENG-N-DST !
  TRUE ;

\ ---- Load MFB1 (+ optional CFG2) ROM from ENG-ROM[0..len) ----
: ENG-LOAD-ROM ( len -- ok )
  DUP 24 < OVER ENG-ROM-CAP > OR IF DROP FALSE EXIT THEN
  ENG-ROM-LEN !
  \ Verify magic "MFB1"
  ENG-ROM 4 S" MFB1" STR= 0= IF 0 ENG-ROM-LEN ! FALSE EXIT THEN
  ENG-ROM 4 + ROM-U16 DUP ENG-MAX-STR > IF DROP FALSE EXIT THEN ENG-N-STR !
  ENG-ROM 6 + ROM-U16 DUP ENG-MAX-AUTOS > IF DROP FALSE EXIT THEN ENG-N-AUTOS !
  ENG-ROM 8 + ROM-U16 DUP ENG-MAX-TRIGS > IF DROP FALSE EXIT THEN ENG-N-TRIGS !
  ENG-ROM 10 + ROM-U16 ENG-CODE-LEN !
  ENG-ROM 12 + ROM-U32 LR-SB !
  ENG-ROM 16 + ROM-U32 LR-FLG !
  LR-FLG @ 1 AND 0<> IF 32 ELSE 30 THEN LR-TLEN !

  \ Clear runtime tables
  EA-TABLE ENG-MAX-AUTOS EA-STRIDE * ERASE
  ET-TABLE ENG-MAX-TRIGS ET-STRIDE * ERASE
  TK-TABLE ENG-MAX-TASKS TK-STRIDE * ERASE
  HLD-TABLE ENG-MAX-HOLDS HLD-STRIDE * ERASE

  24 LR-OFF !
  \ Parse string table
  ENG-N-STR @ 0 ?DO
    LR-OFF @ 2 + ENG-ROM-LEN @ > IF FALSE UNLOOP EXIT THEN
    ENG-ROM LR-OFF @ + ROM-U16
    2 LR-OFF +!
    LR-OFF @ ENG-STR-OFF I CELLS + !
    DUP ENG-STR-LEN I CELLS + !
    1+ LR-OFF +!
  LOOP
  LR-OFF @ 24 LR-SB @ + <> IF FALSE EXIT THEN

  \ Parse automations & scripts
  ENG-N-AUTOS @ 0 ?DO
    ENG-ROM LR-OFF @ + LR-PTR !
    LR-PTR @ 0 + ROM-U16  I EA-BASE 0 + !
    LR-PTR @ 2 + ROM-U16  I EA-BASE 8 + !
    LR-PTR @ 4 + ROM-U16  I EA-BASE 16 + !
    LR-PTR @ 6 + C@       I EA-BASE 24 + !
    LR-PTR @ 7 + C@       I EA-BASE 32 + !
    LR-PTR @ 8 + ROM-U16  I EA-BASE 40 + !
    LR-PTR @ 10 + ROM-U16 I EA-BASE 48 + !
    LR-PTR @ 12 + ROM-U16 I EA-BASE 56 + !
    LR-PTR @ 7 + C@ 0<> IF TRUE ELSE FALSE THEN I EA-BASE 64 + !
    65535 I EA-BASE 88 + !
    14 LR-OFF +!
  LOOP

  \ Parse triggers
  ENG-N-TRIGS @ 0 ?DO
    ENG-ROM LR-OFF @ + LR-PTR !
    LR-PTR @ 0 + ROM-U16  I ET-BASE 0 + !
    LR-PTR @ 2 + C@       I ET-BASE 8 + !
    LR-PTR @ 3 + C@       I ET-BASE 16 + !
    LR-PTR @ 4 + ROM-U16  I ET-BASE 24 + !
    LR-PTR @ 6 + ROM-U16  I ET-BASE 32 + !
    LR-PTR @ 8 + ROM-U16  I ET-BASE 40 + !
    LR-PTR @ 10 + ROM-U32 I ET-BASE 48 + !
    LR-PTR @ 14 + @       I ET-BASE 56 + !
    LR-PTR @ 22 + @       I ET-BASE 64 + !
    LR-FLG @ 1 AND 0<> IF LR-PTR @ 30 + ROM-U16 ELSE 65535 THEN I ET-BASE 72 + !
    LR-TLEN @ LR-OFF +!
  LOOP

  LR-OFF @ ENG-CODE-LEN @ + ENG-ROM-LEN @ > IF FALSE EXIT THEN
  ENG-ROM LR-OFF @ + ENG-CODE-ADDR !

  \ Parse optional CFG2 Config-Time Runtime Bundle trailer (devices, helpers, DST)
  LR-OFF @ ENG-CODE-LEN @ + ENG-LOAD-CFG2 0= IF FALSE EXIT THEN

  \ Register automation & script entities (preserving restored last_triggered & on/off state)
  ENG-N-AUTOS @ 0 ?DO
    I EA-BASE 16 + @ ROM-STR S" automation." PREFIX?
    I EA-IS-SCRIPT? OR IF
      I EA-BASE 16 + @ ROM-STR ENT-FIND DUP 0>= IF
        \ Restore enabled/disabled for automations (unless initial_state: true == 3!)
        I EA-IS-SCRIPT? 0= IF
          I EA-BASE 32 + @ 3 <> IF
            DUP ENT-ST-GET S" off" STR= IF FALSE I EA-BASE 64 + ! THEN
          THEN
        THEN
        DUP ENT-ATTR-GET S" last_triggered" SCRATCH-C 39 J-GET-STR IF
          DUP I EA-BASE 96 + !  SCRATCH-C I EA-BASE 104 + ROT CMOVE
        ELSE DROP THEN
        \ If this was restored from disk on boot, clear old slot so boot creates fresh ts & context!
        DUP ENT-REST@ IF
          FALSE OVER ENT-REST!
          FALSE OVER ENT-USED!
        THEN
        DROP
      ELSE DROP THEN
      I LR-BOOT? @ ENG-SYNC-AUTO-ENT
    THEN
  LOOP
  TRUE ;

\ Atomic hot-reload for POST /api/rom: backs up active ROM and rolls back if invalid
VARIABLE SW-A  VARIABLE SW-L
: ENG-SWAP-ROM ( addr len -- ok )
  SW-L ! SW-A !
  SW-L @ 24 < SW-L @ ENG-ROM-CAP > OR IF FALSE EXIT THEN
  SW-A @ 4 S" MFB1" STR= 0= IF FALSE EXIT THEN
  \ Backup currently active ROM
  ENG-ROM-LEN @ ENG-ROM-BAK-LEN !
  ENG-ROM-BAK-LEN @ 0> IF
    ENG-ROM ENG-ROM-BAK ENG-ROM-BAK-LEN @ CMOVE
  THEN
  \ Stage and validate new ROM (preserving live entity states!)
  SW-A @ ENG-ROM SW-L @ CMOVE
  FALSE LR-BOOT? !
  SW-L @ ENG-LOAD-ROM IF
    -1 ENG-LAST-WALL-SEC !
    DISC-ON-MQTT-CONNECTED
    TRUE EXIT
  THEN
  \ Rollback on invalid bundle
  ENG-ROM-BAK-LEN @ 0> IF
    ENG-ROM-BAK ENG-ROM ENG-ROM-BAK-LEN @ CMOVE
    ENG-ROM-BAK-LEN @ ENG-LOAD-ROM DROP
  THEN
  FALSE ;

\ ---- Compile config dir YAML to MFB1 ROM using marge-forth-cc if present ----
512 BUFFER: ENG-CMD-BUF
256 BUFFER: ENG-ROM-PATH
VARIABLE ENG-CFG-A  VARIABLE ENG-CFG-L
VARIABLE ENG-STO-A  VARIABLE ENG-STO-L
256 BUFFER: ENG-BASE-DIR  VARIABLE ENG-BASE-L

: ENG-COMPILE-AND-LOAD ( cfg-a cfg-l sto-a sto-l -- )
  ENG-STO-L ! ENG-STO-A ! ENG-CFG-L ! ENG-CFG-A !
  \ Check if automations.yaml or scripts.yaml exists in cfg dir
  ENG-CFG-A @ ENG-CFG-L @ S" automations.yaml" YH-BUILD-PATH
  YAML-BUF 16 SYS-FILE-READ 0<=
  ENG-CFG-A @ ENG-CFG-L @ S" scripts.yaml" YH-BUILD-PATH
  YAML-BUF 16 SYS-FILE-READ 0<= AND IF EXIT THEN

  \ Build ROM output path: <sto>/hub.mfb (fallback /tmp/forth_ha_hub.mfb)
  SB-TMP4 SB-RESET
  ENG-STO-L @ 0> IF ENG-STO-A @ ENG-STO-L @ SB-TMP4 SB-S S" /hub.mfb" SB-TMP4 SB-S
  ELSE S" /tmp/forth_ha_hub.mfb" SB-TMP4 SB-S THEN
  SB-TMP4 SB-STR 255 MIN DUP >R ENG-ROM-PATH SWAP CMOVE R> >R

  \ Locate tools/forth-cc/target/release/marge-forth-cc relative to binary base dir
  ENG-BASE-DIR 256 SYS-BASE-DIR ENG-BASE-L !
  SB-TMP3 SB-RESET
  ENG-BASE-DIR ENG-BASE-L @ SB-TMP3 SB-S
  S" /../tools/forth-cc/target/release/marge-forth-cc " SB-TMP3 SB-S
  ENG-CFG-A @ ENG-CFG-L @ SB-TMP3 SB-S S" /automations.yaml " SB-TMP3 SB-S
  ENG-ROM-PATH R@ SB-TMP3 SB-S
  S"  --scripts " SB-TMP3 SB-S ENG-CFG-A @ ENG-CFG-L @ SB-TMP3 SB-S S" /scripts.yaml" SB-TMP3 SB-S
  S"  --scenes " SB-TMP3 SB-S ENG-CFG-A @ ENG-CFG-L @ SB-TMP3 SB-S S" /scenes.yaml" SB-TMP3 SB-S
  S"  --allow-skip --emit-script-entries >/dev/null 2>&1" SB-TMP3 SB-S
  SB-TMP3 SB-STR SYS-EXEC 0<> IF
    R> DROP EXIT
  THEN
  ENG-ROM-PATH R> ENG-ROM ENG-ROM-CAP SYS-FILE-READ
  DUP 0> IF ENG-LOAD-ROM DROP ELSE DROP THEN ;

\ ---- Pure Forth MFB1 Bytecode Task Interpreter ----
VARIABLE VM-T    \ current task base addr
VARIABLE VM-PC   \ current bytecode PC
VARIABLE VM-OP
VARIABLE VM-STEPS

: VM-PUSH ( val -- )
  VM-T @ 72 + @ DUP 16 < IF
    DUP CELLS VM-T @ 96 + + ROT SWAP !
    1+ VM-T @ 72 + !
  ELSE 2DROP THEN ;

: VM-POP ( -- val )
  VM-T @ 72 + @ DUP 0> IF
    1- DUP VM-T @ 72 + !
    CELLS VM-T @ 96 + + @
  ELSE DROP 0 THEN ;

: VM-RPUSH ( pc -- )
  VM-T @ 80 + @ DUP 8 < IF
    DUP CELLS VM-T @ 224 + + ROT SWAP !
    1+ VM-T @ 80 + !
  ELSE 2DROP THEN ;

: VM-RPOP ( -- pc|-1 )
  VM-T @ 80 + @ DUP 0> IF
    1- DUP VM-T @ 80 + !
    CELLS VM-T @ 224 + + @
  ELSE DROP -1 THEN ;

: VM-B@ ( -- u8 )
  ENG-CODE-ADDR @ VM-PC @ + C@  1 VM-PC +! ;

: VM-U16@ ( -- u16 )
  ENG-CODE-ADDR @ VM-PC @ + ROM-U16  2 VM-PC +! ;

: VM-I16@ ( -- i16 )
  ENG-CODE-ADDR @ VM-PC @ + ROM-I16  2 VM-PC +! ;

: VM-U32@ ( -- u32 )
  ENG-CODE-ADDR @ VM-PC @ + ROM-U32  4 VM-PC +! ;

: VM-I32@ ( -- i32 )
  ENG-CODE-ADDR @ VM-PC @ + ROM-I32  4 VM-PC +! ;

: VM-U64@ ( -- u64 )
  ENG-CODE-ADDR @ VM-PC @ + @  8 VM-PC +! ;

\ Forward-referenced task spawner helper via variable
VARIABLE VM-SPAWN-XT  0 VM-SPAWN-XT !

\ Execute one MFB1 bytecode task until EXIT, DELAY, WAIT, or step cap.
\ Returns: 0=finished, 1=suspended (delay/wait)
VARIABLE VS-DOM  VARIABLE VS-SVC  VARIABLE VS-EID  VARIABLE VS-ARG  VARIABLE VS-JLEN
VARIABLE VS-LIST
64 BUFFER: VS-NUM-BUF
256 BUFFER: VS-JSON-BUF

: VM-SVC-EXEC ( dom-s svc-s eid-s arg-a arg-l as-list? -- )
  VS-LIST ! >R >R VS-EID ! VS-SVC ! VS-DOM !
  SB-TMP3 SB-RESET
  S" {" SB-TMP3 SB-S
  VS-LIST @ IF
    S" entity_id" SB-TMP3 SB-JSTR S" :[" SB-TMP3 SB-S
    VS-EID @ ROM-STR SB-TMP3 SB-JSTR [CHAR] ] SB-TMP3 SB-C
  ELSE
    S" entity_id" VS-EID @ ROM-STR SB-TMP3 SB-KV-STR
  THEN
  R> R> DUP 0> IF
    [CHAR] , SB-TMP3 SB-C
    VS-SVC @ ROM-STR S" select_option" STR= IF S" option" ELSE
    VS-SVC @ ROM-STR S" set_hvac_mode" STR= IF S" hvac_mode" ELSE
    S" value" THEN THEN
    2SWAP SB-TMP3 SB-KV-STR
  ELSE 2DROP THEN
  S" }" SB-TMP3 SB-S
  SB-TMP3 SB-STR 255 MIN DUP VS-JLEN ! VS-JSON-BUF SWAP CMOVE
  \ Reuse this automation/script run's context.id + parent_id + user_id!
  VM-T @ 360 + SC-FORCE-CID-A !  VM-T @ 352 + @ SC-FORCE-CID-L !
  VS-DOM @ ROM-STR VS-SVC @ ROM-STR VS-JSON-BUF VS-JLEN @
  VM-T @ 440 + VM-T @ 432 + @  VM-T @ 400 + VM-T @ 392 + @
  SVC-CALL DROP ;

: VM-RUN-TASK ( tk-idx -- done? )
  TK-BASE VM-T !
  VM-T @ 40 + @ VM-PC !
  0 VM-STEPS !
  BEGIN
    VM-PC @ ENG-CODE-LEN @ >= VM-STEPS @ 2048 >= OR IF TRUE EXIT THEN
    1 VM-STEPS +!
    VM-B@ VM-OP !

    VM-OP @ 0 = IF TRUE EXIT THEN  \ OP_EXIT
    VM-OP @ 0x01 = IF VM-I32@ VM-PUSH ELSE
    VM-OP @ 0x03 = IF VM-POP DUP VM-PUSH VM-PUSH ELSE
    VM-OP @ 0x04 = IF VM-POP DROP ELSE
    VM-OP @ 0x07 = IF VM-POP VM-POP AND 0<> IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x08 = IF VM-POP VM-POP OR 0<> IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x09 = IF VM-POP 0= IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x0E = IF VM-I16@ VM-PC @ + VM-PC ! ELSE
    VM-OP @ 0x0F = IF VM-I16@ VM-POP 0= IF VM-PC @ + VM-PC ! ELSE DROP THEN ELSE
    VM-OP @ 0x10 = IF  \ OP_STATE_EQ (eid_s, state_s)
      VM-U16@ VM-U16@ >R
      ROM-STR ENT-FIND DUP 0>= IF
        ENT-ST-GET R> ROM-STR STR= IF 1 ELSE 0 THEN
      ELSE DROP R> DROP 0 THEN
      VM-PUSH
    ELSE
    VM-OP @ 0x11 = IF  \ OP_STATE_NUM_CMP (eid_s, mask, above_u64, below_u64)
      VM-U16@ VM-B@ VM-U64@ VM-U64@ >R >R >R
      ROM-STR ENT-FIND DUP 0>= IF
        ENT-ST-GET R> R> R> SYS-F64-CMP IF 1 ELSE 0 THEN
      ELSE DROP R> DROP R> DROP R> DROP 0 THEN
      VM-PUSH
    ELSE
    VM-OP @ 0x12 = IF  \ OP_SVC_CALL (target list: entity_id: ["..."])
      VM-U16@ VM-U16@ VM-U16@ 0 0 TRUE VM-SVC-EXEC
    ELSE
    VM-OP @ 0x17 = IF  \ OP_SVC_CALL_ONE (scalar data: entity_id: "...")
      VM-U16@ VM-U16@ VM-U16@ 0 0 FALSE VM-SVC-EXEC
    ELSE
    VM-OP @ 0x13 = IF  \ OP_MQTT_PUB (topic_s, payload_s, qos, retain) -> call mqtt.publish service!
      VM-U16@ VM-U16@ VM-B@ VM-B@ >R >R >R >R
      SB-TMP3 SB-RESET S" {" SB-TMP3 SB-S
      S" topic" R> ROM-STR SB-TMP3 SB-KV-STR
      [CHAR] , SB-TMP3 SB-C S" payload" R> ROM-STR SB-TMP3 SB-KV-STR
      R> DUP 0> IF [CHAR] , SB-TMP3 SB-C S" qos" ROT SB-TMP3 SB-KV-INT ELSE DROP THEN
      R> DUP 0<> IF [CHAR] , SB-TMP3 SB-C S" retain" SWAP 0<> SB-TMP3 SB-KV-BOOL ELSE DROP THEN
      S" }" SB-TMP3 SB-S
      SB-TMP3 SB-STR 255 MIN DUP VS-JLEN ! VS-JSON-BUF SWAP CMOVE
      VM-T @ 360 + SC-FORCE-CID-A !  VM-T @ 352 + @ SC-FORCE-CID-L !
      S" mqtt" S" publish" VS-JSON-BUF VS-JLEN @
      VM-T @ 440 + VM-T @ 432 + @  VM-T @ 400 + VM-T @ 392 + @
      SVC-CALL DROP
    ELSE
    VM-OP @ 0x14 = IF  \ OP_DELAY_MS (u32 ms)
      VM-U32@ DUP 0> IF
        DUP 1000000 * SYS-NOW-NS + VM-T @ 88 + !
        TRUE VM-T @ 8 + !
        VM-PC @ VM-T @ 40 + !
        \ If this is a script.*, set last_action="delay H:MM:SS" and sync state
        VM-T @ 32 + @ EA-IS-SCRIPT? IF
          1000 /  \ seconds
          SB-TMP3 SB-RESET S" delay " SB-TMP3 SB-S
          DUP 3600 / SB-TMP3 SB-INT  [CHAR] : SB-TMP3 SB-C
          DUP 3600 MOD 60 / DUP 10 < IF [CHAR] 0 SB-TMP3 SB-C THEN SB-TMP3 SB-INT  [CHAR] : SB-TMP3 SB-C
          60 MOD DUP 10 < IF [CHAR] 0 SB-TMP3 SB-C THEN SB-TMP3 SB-INT
          SB-TMP3 SB-STR VM-T @ 32 + @ EA-LACT-SET
          VM-T @ 32 + @ FALSE
          VM-T @ 360 + VM-T @ 352 + @
          VM-T @ 400 + VM-T @ 392 + @
          VM-T @ 440 + VM-T @ 432 + @
          ENG-SYNC-AUTO-ENT-FULL
        ELSE DROP THEN
        FALSE EXIT
      ELSE DROP THEN
    ELSE
    VM-OP @ 0x15 = IF  \ OP_ASSERT_COND
      VM-POP 0= IF TRUE EXIT THEN
    ELSE
    VM-OP @ 0x16 = IF  \ OP_DEC_JNZ
      VM-I16@ VM-POP 1- DUP 0> IF
        VM-PUSH VM-PC @ + VM-PC !
      ELSE 2DROP THEN
    ELSE
    VM-OP @ 0x18 = IF  \ OP_CALL_SUB
      VM-U16@ VM-PC @ VM-RPUSH VM-PC !
    ELSE
    VM-OP @ 0x19 = IF  \ OP_RET
      VM-RPOP DUP 0< IF DROP TRUE EXIT THEN VM-PC !
    ELSE
    VM-OP @ 0x1A = IF  \ OP_TRIG_ID_EQ
      VM-U16@ ROM-STR VM-T @ 48 + @ ROM-STR STR= IF 1 ELSE 0 THEN VM-PUSH
    ELSE
    VM-OP @ 0x1B = IF  \ OP_SVC_CALL_ARG
      VM-U16@ VM-U16@ VM-U16@ VM-U16@ ROM-STR TRUE VM-SVC-EXEC
    ELSE
    VM-OP @ 0x1C = IF  \ OP_SVC_CALL_NUM
      VM-U16@ VM-U16@ VM-U16@
      VM-POP FALSE VS-NUM-BUF 64 SYS-F64-FMT
      VS-NUM-BUF SWAP TRUE VM-SVC-EXEC
    ELSE
    VM-OP @ 0x1D = IF  \ OP_WAIT_STATE (eid_s, to_s, timeout_ms, cont)
      VM-U16@ VM-T @ 56 + !
      VM-U16@ VM-T @ 64 + !
      VM-U32@ DUP 0> IF 1000000 * SYS-NOW-NS + ELSE DROP 0 THEN VM-T @ 88 + !
      VM-B@ VM-T @ 24 + !
      TRUE VM-T @ 16 + !
      VM-PC @ VM-T @ 40 + !
      FALSE EXIT
    ELSE
    VM-OP @ 0x20 = IF VM-POP VM-POP + VM-PUSH ELSE
    VM-OP @ 0x21 = IF VM-POP VM-POP SWAP - VM-PUSH ELSE
    VM-OP @ 0x22 = IF  \ OP_MUL_FP
      VM-POP VM-POP * DUP 0>= IF 500 + ELSE 500 - THEN 1000 / VM-PUSH
    ELSE
    VM-OP @ 0x23 = IF  \ OP_DIV_FP
      VM-POP DUP 0= IF DROP TRUE EXIT THEN VM-POP 1000 * SWAP / VM-PUSH
    ELSE
    VM-OP @ 0x24 = IF VM-POP VM-POP MIN VM-PUSH ELSE
    VM-OP @ 0x25 = IF VM-POP VM-POP MAX VM-PUSH ELSE
    VM-OP @ 0x26 = IF VM-POP VM-POP SWAP > IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x27 = IF VM-POP VM-POP SWAP < IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x28 = IF VM-POP VM-POP SWAP >= IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x29 = IF VM-POP VM-POP SWAP <= IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x2A = IF VM-POP VM-POP = IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x2B = IF  \ OP_GET_NUM_DEF
      VM-U16@ VM-I32@ >R
      ROM-STR ENT-FIND DUP 0>= IF
        ENT-ST-GET SYS-F64-PARSE IF R> DROP ELSE DROP R> THEN
      ELSE DROP R> THEN
      VM-PUSH
    ELSE
    VM-OP @ 0x2C = IF  \ OP_SET_NUM
      VM-U16@ ROM-STR
      VM-POP FALSE VS-NUM-BUF 64 SYS-F64-FMT
      ES-RESET-CTX
      VS-NUM-BUF SWAP ES-ST-L ! ES-ST-A !
      ES-ID-L ! ES-ID-A !
      S" {}" ES-AT-L ! ES-AT-A !
      ENT-COMMIT DROP DROP DROP
    ELSE
    VM-OP @ 0x2D = IF  \ OP_LOAD_VAR
      VM-B@ 7 AND CELLS VM-T @ 288 + + @ VM-PUSH
    ELSE
    VM-OP @ 0x2E = IF  \ OP_STORE_VAR
      VM-B@ 7 AND CELLS VM-T @ 288 + + VM-POP SWAP !
    ELSE
    VM-OP @ 0x2F = IF  \ OP_MOD_FP
      VM-POP DUP 0= IF DROP TRUE EXIT THEN VM-POP SWAP MOD VM-PUSH
    ELSE
      TRUE EXIT  \ unknown opcode
    THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN
    THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN
    THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN
  AGAIN ;

512 BUFFER: COND-TASK
: ENG-CHECK-COND ( aidx trig-id-str -- ok )
  SWAP EA-BASE 48 + @ DUP 65535 = IF 2DROP TRUE EXIT THEN
  COND-TASK 512 ERASE
  COND-TASK 40 + !   \ pc = cond_pc
  COND-TASK 48 + !   \ trig_id_str
  COND-TASK VM-T !
  COND-TASK 40 + @ VM-PC !
  0 VM-STEPS !
  BEGIN
    VM-PC @ ENG-CODE-LEN @ >= VM-STEPS @ 512 >= OR IF FALSE EXIT THEN
    1 VM-STEPS +!
    VM-B@ VM-OP !
    VM-OP @ 0 = IF VM-POP 0<> EXIT THEN
    VM-OP @ 0x01 = IF VM-I32@ VM-PUSH ELSE
    VM-OP @ 0x03 = IF VM-POP DUP VM-PUSH VM-PUSH ELSE
    VM-OP @ 0x04 = IF VM-POP DROP ELSE
    VM-OP @ 0x07 = IF VM-POP VM-POP AND 0<> IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x08 = IF VM-POP VM-POP OR 0<> IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x09 = IF VM-POP 0= IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x0E = IF VM-I16@ VM-PC @ + VM-PC ! ELSE
    VM-OP @ 0x0F = IF VM-I16@ VM-POP 0= IF VM-PC @ + VM-PC ! ELSE DROP THEN ELSE
    VM-OP @ 0x10 = IF
      VM-U16@ VM-U16@ >R
      ROM-STR ENT-FIND DUP 0>= IF ENT-ST-GET R> ROM-STR STR= IF 1 ELSE 0 THEN
      ELSE DROP R> DROP 0 THEN VM-PUSH
    ELSE
    VM-OP @ 0x11 = IF
      VM-U16@ VM-B@ VM-U64@ VM-U64@ >R >R >R
      ROM-STR ENT-FIND DUP 0>= IF ENT-ST-GET R> R> R> SYS-F64-CMP IF 1 ELSE 0 THEN
      ELSE DROP R> DROP R> DROP R> DROP 0 THEN VM-PUSH
    ELSE
    VM-OP @ 0x1A = IF
      VM-U16@ ROM-STR VM-T @ 48 + @ ROM-STR STR= IF 1 ELSE 0 THEN VM-PUSH
    ELSE
    VM-OP @ 0x26 = IF VM-POP VM-POP SWAP > IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x27 = IF VM-POP VM-POP SWAP < IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x28 = IF VM-POP VM-POP SWAP >= IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x29 = IF VM-POP VM-POP SWAP <= IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x2A = IF VM-POP VM-POP = IF 1 ELSE 0 THEN VM-PUSH ELSE
    VM-OP @ 0x2B = IF
      VM-U16@ VM-I32@ >R
      ROM-STR ENT-FIND DUP 0>= IF ENT-ST-GET SYS-F64-PARSE IF R> DROP ELSE DROP R> THEN
      ELSE DROP R> THEN VM-PUSH
    ELSE
      FALSE EXIT
    THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN THEN
  AGAIN ;

\ Active trigger source & parent context (set right before calling ENG-FIRE-AUTO)
128 BUFFER: FA-SRC-BUF   VARIABLE FA-SRC-L   0 FA-SRC-L !
 32 BUFFER: FA-PID-BUF   VARIABLE FA-PID-L   0 FA-PID-L !
 32 BUFFER: FA-RID-BUF
VARIABLE FA-USE-CALLER   FALSE FA-USE-CALLER !

: FA-SET-SRC ( a u -- ) 127 MIN DUP FA-SRC-L ! FA-SRC-BUF SWAP CMOVE ;
: FA-SET-PID ( a u -- ) 31 MIN DUP FA-PID-L ! FA-PID-BUF SWAP CMOVE ;

\ Finish a task and decrement automation/script current_runs (and dequeue if queued!)
VARIABLE FT-AI  VARIABLE FT-ASYNC
32 BUFFER: FT-CID   VARIABLE FT-CIDL
32 BUFFER: FT-PID   VARIABLE FT-PIDL
40 BUFFER: FT-UID   VARIABLE FT-UIDL
: ENG-FINISH-TASK-EX ( tk-idx async? -- )
  FT-ASYNC !
  DUP TK-BASE >R
  R@ 32 + @ FT-AI !
  R@ 352 + @ 31 MIN DUP FT-CIDL ! R@ 360 + FT-CID ROT CMOVE
  R@ 392 + @ 31 MIN DUP FT-PIDL ! R@ 400 + FT-PID ROT CMOVE
  R@ 432 + @ 39 MIN DUP FT-UIDL ! R@ 440 + FT-UID ROT CMOVE
  R> 512 ERASE DROP
  FT-AI @ EA-BASE 72 + @ 1- 0 MAX DUP FT-AI @ EA-BASE 72 + !
  0= IF FT-AI @ EA-LACT-CLR THEN
  FT-ASYNC @ IF
    FT-AI @ FALSE ENG-SYNC-AUTO-ENT
  ELSE
    FT-AI @ FALSE FT-CID FT-CIDL @ FT-PID FT-PIDL @ FT-UID FT-UIDL @ ENG-SYNC-AUTO-ENT-FULL
  THEN
  \ If queued_runs > 0, launch next queued run!
  FT-AI @ EA-BASE 80 + @ 0> IF
    -1 FT-AI @ EA-BASE 80 + +!
    0 FA-PID-L !  S" queued" FA-SET-SRC
    FT-AI @  FT-AI @ EA-BASE 88 + @  TRUE
    VM-SPAWN-XT @ EXECUTE
  THEN ;

: ENG-FINISH-TASK ( tk-idx -- ) FALSE ENG-FINISH-TASK-EX ;

\ Fire an automation or script (checking mode: single/restart/queued/parallel)
VARIABLE FA-AI   VARIABLE FA-TID   VARIABLE FA-SKIP-COND   VARIABLE FA-TK
40 BUFFER: FA-TS-BUF
: ENG-FIRE-AUTO ( aidx trig-id-str skip-cond? -- )
  FA-SKIP-COND ! FA-TID ! FA-AI !
  FA-AI @ EA-BASE 64 + @ 0= FA-SKIP-COND @ 0= AND IF FALSE FA-USE-CALLER ! EXIT THEN
  FA-SKIP-COND @ 0= IF
    FA-AI @ FA-TID @ ENG-CHECK-COND 0= IF FALSE FA-USE-CALLER ! EXIT THEN
  THEN
  \ Handle run mode
  FA-AI @ EA-BASE 72 + @ 0> IF
    FA-AI @ EA-BASE 24 + @
    DUP 0 = IF DROP FALSE FA-USE-CALLER ! EXIT THEN  \ single: drop
    DUP 1 = IF  \ restart: cancel existing tasks for this auto
      DROP
      ENG-MAX-TASKS 0 DO
        I TK-BASE @ 0<> I TK-BASE 32 + @ FA-AI @ = AND IF
          I TK-BASE 512 ERASE
        THEN
      LOOP
      0 FA-AI @ EA-BASE 72 + !
    ELSE DUP 2 = IF  \ queued
      DROP
      FA-AI @ EA-BASE 80 + @ FA-AI @ EA-BASE 40 + @ < IF
        1 FA-AI @ EA-BASE 80 + +!
        FA-TID @ FA-AI @ EA-BASE 88 + !
      THEN FALSE FA-USE-CALLER ! EXIT
    ELSE  \ parallel
      DROP
      FA-AI @ EA-BASE 72 + @ FA-AI @ EA-BASE 40 + @ >= IF FALSE FA-USE-CALLER ! EXIT THEN
    THEN THEN
  THEN

  \ Allocate task slot
  -1 ENG-MAX-TASKS 0 DO I TK-BASE @ 0= IF DROP I LEAVE THEN LOOP
  DUP 0< IF DROP FALSE FA-USE-CALLER ! EXIT THEN FA-TK !

  FA-TK @ TK-BASE 512 ERASE
  TRUE FA-TK @ TK-BASE !
  FA-AI @ FA-TK @ TK-BASE 32 + !
  FA-AI @ EA-BASE 56 + @ FA-TK @ TK-BASE 40 + !
  FA-TID @ FA-TK @ TK-BASE 48 + !
  \ Context: scripts reuse caller's (cid, pid, uid); automations create new run_cid with parent_id
  FA-USE-CALLER @ IF
    FALSE FA-USE-CALLER !
    SC-CID-L @ 31 MIN DUP FA-TK @ TK-BASE 352 + !
    SC-CID-A @ FA-TK @ TK-BASE 360 + ROT CMOVE
    SC-PID-L @ 31 MIN DUP FA-TK @ TK-BASE 392 + !
    SC-PID-A @ FA-TK @ TK-BASE 400 + ROT CMOVE
    SC-UID-L @ 39 MIN DUP FA-TK @ TK-BASE 432 + !
    SC-UID-A @ FA-TK @ TK-BASE 440 + ROT CMOVE
  ELSE
    FA-TK @ TK-BASE 360 + SYS-RAND-ULID FA-TK @ TK-BASE 352 + !
    FA-PID-L @ DUP FA-TK @ TK-BASE 392 + !
    FA-PID-BUF FA-TK @ TK-BASE 400 + ROT CMOVE
    0 FA-TK @ TK-BASE 432 + !
  THEN
  FA-RID-BUF SYS-RAND-ULID DROP

  1 FA-AI @ EA-BASE 72 + +!
  FA-TS-BUF 40 NOW-UTC
  DUP FA-AI @ EA-BASE 96 + !
  FA-TS-BUF FA-AI @ EA-BASE 104 + ROT CMOVE
  \ Sync automation/script entity state with shared (cid, pid, uid)
  FA-AI @ FALSE
  FA-TK @ TK-BASE 360 + FA-TK @ TK-BASE 352 + @
  FA-TK @ TK-BASE 400 + FA-TK @ TK-BASE 392 + @
  FA-TK @ TK-BASE 440 + FA-TK @ TK-BASE 432 + @
  ENG-SYNC-AUTO-ENT-FULL

  \ Emit script_started (for scripts) or automation_triggered (for automations)
  SB-TMP1 SB-RESET
  S" {" SB-TMP1 SB-S
  S" name" FA-AI @ EA-BASE 8 + @ ROM-STR SB-TMP1 SB-KV-STR
  [CHAR] , SB-TMP1 SB-C
  S" entity_id" FA-AI @ EA-BASE 16 + @ ROM-STR SB-TMP1 SB-KV-STR
  FA-AI @ EA-IS-SCRIPT? 0= FA-SRC-L @ 0> AND IF
    [CHAR] , SB-TMP1 SB-C S" source" FA-SRC-BUF FA-SRC-L @ SB-TMP1 SB-KV-STR
  THEN
  FA-AI @ EA-BASE @ ROM-STR DUP 0> IF
    [CHAR] , SB-TMP1 SB-C S" item_id" 2SWAP SB-TMP1 SB-KV-STR
  ELSE 2DROP THEN
  [CHAR] , SB-TMP1 SB-C
  S" run_id" FA-RID-BUF 26 SB-TMP1 SB-KV-STR
  S" }" SB-TMP1 SB-S
  FA-AI @ EA-IS-SCRIPT? IF S" script_started" ELSE S" automation_triggered" THEN
  SB-TMP1 SB-STR
  FA-TK @ TK-BASE 360 + FA-TK @ TK-BASE 352 + @
  FA-TK @ TK-BASE 400 + FA-TK @ TK-BASE 392 + @
  FA-TK @ TK-BASE 440 + FA-TK @ TK-BASE 432 + @
  EMIT-BUS-EVENT

  \ Run task immediately until done or suspended
  FA-TK @ VM-RUN-TASK IF
    FA-TK @ ENG-FINISH-TASK
  THEN ;

' ENG-FIRE-AUTO VM-SPAWN-XT !

\ ---- Trigger Matching on State Change, Bus Event & Wall Clock ----
VARIABLE OS-EA  VARIABLE OS-EL  VARIABLE OS-OA  VARIABLE OS-OL
VARIABLE OS-NA  VARIABLE OS-NL  VARIABLE OS-NEW?
VARIABLE OS-TI  VARIABLE OS-CA  VARIABLE OS-CL

: ENG-CANCEL-HOLD ( tidx -- )
  ENG-MAX-HOLDS 0 DO
    I HLD-BASE @ 0<> I HLD-BASE 8 + @ OVER = AND IF
      I HLD-BASE 32 ERASE
    THEN
  LOOP DROP ;

: ENG-ARM-HOLD ( tidx hold-ms -- )
  SWAP DUP ENG-CANCEL-HOLD
  -1 ENG-MAX-HOLDS 0 DO I HLD-BASE @ 0= IF DROP I LEAVE THEN LOOP
  DUP 0< IF 2DROP DROP EXIT THEN
  HLD-BASE >R
  TRUE R@ !
  DUP R@ 8 + !
  ET-BASE 72 + @ R@ 24 + !
  1000000 * SYS-NOW-NS + R> 16 + ! ;

\ Iterative 16-slot state-change queue so nested ENT-COMMIT never clobbers OS-*/VM-* globals
16 CONSTANT EQ-MAX
512 CONSTANT EQ-STRIDE
EQ-MAX EQ-STRIDE * BUFFER: EQ-BUF
VARIABLE EQ-HEAD   0 EQ-HEAD !
VARIABLE EQ-TAIL   0 EQ-TAIL !
VARIABLE EQ-CNT    0 EQ-CNT !
VARIABLE EQ-BUSY   FALSE EQ-BUSY !

: EQ-SLOT ( i -- a ) EQ-STRIDE * EQ-BUF + ;

: ENG-DISPATCH-ONE-SC ( -- )
  \ 1. Check waiting tasks (wait_for_trigger)
  ENG-MAX-TASKS 0 DO
    I TK-BASE @ 0<> I TK-BASE 16 + @ 0<> AND IF
      I TK-BASE 56 + @ ROM-STR OS-EA @ OS-EL @ STR= IF
        I TK-BASE 64 + @ DUP 65535 = IF DROP TRUE ELSE ROM-STR OS-NA @ OS-NL @ STR= THEN IF
          FALSE I TK-BASE 16 + !
          I VM-RUN-TASK IF I ENG-FINISH-TASK THEN
        THEN
      THEN
    THEN
  LOOP
  \ 2. Check automation triggers (state & numeric_state)
  ENG-N-TRIGS @ 0 ?DO
    I OS-TI !
    I ET-BASE 24 + @ ROM-STR OS-EA @ OS-EL @ STR= IF
      I ET-BASE 8 + @
      DUP 0 = IF
        DROP
        I ET-BASE 40 + @ DUP 65535 <> IF
          ROM-STR 2DUP OS-NA @ OS-NL @ STR= IF
            OS-OA @ OS-OL @ STR= 0=
          ELSE 2DROP I ENG-CANCEL-HOLD FALSE THEN
        ELSE DROP TRUE THEN
        IF
          I ET-BASE 32 + @ DUP 65535 <> IF
            ROM-STR OS-OA @ OS-OL @ STR=
          ELSE DROP TRUE THEN
        ELSE FALSE THEN
        IF
          I ET-BASE 48 + @ DUP 0> IF
            I SWAP ENG-ARM-HOLD
          ELSE
            DROP
            SB-TMP4 SB-RESET S" state of " SB-TMP4 SB-S OS-EA @ OS-EL @ SB-TMP4 SB-S
            SB-TMP4 SB-STR FA-SET-SRC
            OS-CA @ OS-CL @ FA-SET-PID
            I ET-BASE @ I ET-BASE 72 + @ FALSE ENG-FIRE-AUTO
          THEN
        THEN
      ELSE DUP 2 = IF
        DROP
        OS-NA @ OS-NL @ I ET-BASE 16 + @ I ET-BASE 56 + @ I ET-BASE 64 + @ SYS-F64-CMP
        IF
          OS-OL @ 0= IF TRUE ELSE
            OS-OA @ OS-OL @ I ET-BASE 16 + @ I ET-BASE 56 + @ I ET-BASE 64 + @ SYS-F64-CMP 0=
          THEN
          IF
            I ET-BASE 48 + @ DUP 0> IF I SWAP ENG-ARM-HOLD
            ELSE
              DROP
              SB-TMP4 SB-RESET S" numeric state of " SB-TMP4 SB-S OS-EA @ OS-EL @ SB-TMP4 SB-S
              SB-TMP4 SB-STR FA-SET-SRC
              OS-CA @ OS-CL @ FA-SET-PID
              I ET-BASE @ I ET-BASE 72 + @ FALSE ENG-FIRE-AUTO
            THEN
          THEN
        ELSE
          I ENG-CANCEL-HOLD
        THEN
      ELSE DROP THEN THEN
    THEN
  LOOP ;

VARIABLE EQ-S
: ENG-ON-STATE-CHANGE ( eid el old ol new nl created? -- )
  EQ-CNT @ EQ-MAX >= IF DROP 2DROP 2DROP 2DROP EXIT THEN
  EQ-TAIL @ EQ-SLOT EQ-S !
  EQ-S @ !                                \ +0 created?
  EQ-S @ 256 264 127 ENT-COPY-FIELD       \ new
  EQ-S @ 128 136 119 ENT-COPY-FIELD       \ old
  EQ-S @   8  16 111 ENT-COPY-FIELD       \ eid
  LAST-EVT-CID LAST-EVT-CID-L @ EQ-S @ 400 408 31 ENT-COPY-FIELD  \ trig cid
  EQ-TAIL @ 1+ EQ-MAX MOD EQ-TAIL !
  1 EQ-CNT +!
  EQ-BUSY @ IF EXIT THEN
  TRUE EQ-BUSY !
  BEGIN EQ-CNT @ 0> WHILE
    EQ-HEAD @ EQ-SLOT EQ-S !
    EQ-S @ 16 +  EQ-S @ 8 + @    OS-EL ! OS-EA !
    EQ-S @ 136 + EQ-S @ 128 + @  OS-OL ! OS-OA !
    EQ-S @ 264 + EQ-S @ 256 + @  OS-NL ! OS-NA !
    EQ-S @ 408 + EQ-S @ 400 + @  OS-CL ! OS-CA !
    EQ-S @ @                     OS-NEW? !
    EQ-HEAD @ 1+ EQ-MAX MOD EQ-HEAD !
    -1 EQ-CNT +!
    ENG-DISPATCH-ONE-SC
  REPEAT
  FALSE EQ-BUSY ! ;

\ Handle bus event trigger (TRIG_EVENT = 1)
VARIABLE OE-A  VARIABLE OE-L
32 BUFFER: OE-CID  VARIABLE OE-CIDL
: ENG-ON-EVENT ( etype el -- )
  OE-L ! OE-A !
  LAST-EVT-CID-L @ DUP OE-CIDL ! LAST-EVT-CID OE-CID ROT CMOVE
  ENG-N-TRIGS @ 0 ?DO
    I ET-BASE 8 + @ 1 = IF
      I ET-BASE 24 + @ ROM-STR OE-A @ OE-L @ STR= IF
        SB-TMP4 SB-RESET S" event '" SB-TMP4 SB-S OE-A @ OE-L @ SB-TMP4 SB-S [CHAR] ' SB-TMP4 SB-C
        SB-TMP4 SB-STR FA-SET-SRC
        OE-CID OE-CIDL @ FA-SET-PID
        I ET-BASE @ I ET-BASE 72 + @ FALSE ENG-FIRE-AUTO
      THEN
    THEN
  LOOP ;

\ Check time_pattern field byte (0xFF=any, 0x80|step=/step, else exact)
: TP-MATCH? ( val spec -- flag )
  DUP 255 = IF 2DROP TRUE EXIT THEN
  DUP 128 AND 0<> IF
    127 AND DUP 0= IF 2DROP FALSE EXIT THEN
    MOD 0= EXIT
  THEN
  = ;

\ Tick timers (delays, wait timeouts, for: holds, time & time_pattern triggers)
VARIABLE ET-NOW  VARIABLE ET-HH  VARIABLE ET-MM  VARIABLE ET-SS  VARIABLE ET-WD
VARIABLE ET-SEC-OF-DAY  VARIABLE HT-TIDX  VARIABLE HT-TID
: ENG-TICK ( -- )
  SYS-NOW-NS ET-NOW !
  \ 1. Expired hold timers
  ENG-MAX-HOLDS 0 DO
    I HLD-BASE @ 0<> IF
      I HLD-BASE 16 + @ ET-NOW @ <= IF
        I HLD-BASE 8 + @ HT-TIDX !
        I HLD-BASE 24 + @ HT-TID !
        I HLD-BASE 32 ERASE
        0 FA-PID-L !
        SB-TMP4 SB-RESET S" state of " SB-TMP4 SB-S HT-TIDX @ ET-BASE 24 + @ ROM-STR SB-TMP4 SB-S
        SB-TMP4 SB-STR FA-SET-SRC
        HT-TIDX @ ET-BASE @ HT-TID @ FALSE ENG-FIRE-AUTO
      THEN
    THEN
  LOOP
  \ 2. Expired delay / wait_for_trigger timeouts
  ENG-MAX-TASKS 0 DO
    I TK-BASE @ 0<> IF
      I TK-BASE 8 + @ 0<> IF  \ sleeping (delay)
        I TK-BASE 88 + @ ET-NOW @ <= IF
          FALSE I TK-BASE 8 + !
          I VM-RUN-TASK IF I TRUE ENG-FINISH-TASK-EX THEN
        THEN
      ELSE I TK-BASE 16 + @ 0<> I TK-BASE 88 + @ 0> AND IF  \ wait timeout
        I TK-BASE 88 + @ ET-NOW @ <= IF
          FALSE I TK-BASE 16 + !
          I TK-BASE 24 + @ 0<> IF
            I VM-RUN-TASK IF I TRUE ENG-FINISH-TASK-EX THEN
          ELSE
            I TRUE ENG-FINISH-TASK-EX
          THEN
        THEN
      THEN THEN
    THEN
  LOOP
  \ 3. Wall-clock triggers (TRIG_TIME=3, TRIG_TIME_PATTERN=4) once per wall second
  ET-NOW @ 1000000000 /
  DUP ENG-LAST-WALL-SEC @ = IF DROP EXIT THEN
  ENG-LAST-WALL-SEC !
  ET-NOW @ ENG-WALL-HMS ET-WD ! ET-SS ! ET-MM ! ET-HH !
  ET-HH @ 3600 * ET-MM @ 60 * + ET-SS @ + ET-SEC-OF-DAY !
  ENG-N-TRIGS @ 0 ?DO
    I ET-BASE 8 + @
    DUP 3 = IF  \ TRIG_TIME
      DROP
      I ET-BASE 48 + @ ET-SEC-OF-DAY @ = IF
        I ET-BASE 16 + @ DUP 0= SWAP 1 ET-WD @ LSHIFT AND 0<> OR IF
          0 FA-PID-L !  S" time" FA-SET-SRC
          I ET-BASE @ I ET-BASE 72 + @ FALSE ENG-FIRE-AUTO
        THEN
      THEN
    ELSE DUP 4 = IF  \ TRIG_TIME_PATTERN
      DROP
      I ET-BASE 48 + @ >R
      ET-HH @ R@ 255 AND TP-MATCH?
      ET-MM @ R@ 8 RSHIFT 255 AND TP-MATCH? AND
      ET-SS @ R> 16 RSHIFT 255 AND TP-MATCH? AND IF
        0 FA-PID-L !  S" time pattern" FA-SET-SRC
        I ET-BASE @ I ET-BASE 72 + @ FALSE ENG-FIRE-AUTO
      THEN
    ELSE DROP THEN THEN
  LOOP ;

\ ---- automation.* & script.* Service Call Hooks ----
VARIABLE SA-EA  VARIABLE SA-EL  VARIABLE SA-SA  VARIABLE SA-SL
VARIABLE SA-DA  VARIABLE SA-DL  VARIABLE SA-SKIP  VARIABLE SA-STOP
VARIABLE CAT-AI
: ENG-CANCEL-AUTO-TASKS ( aidx -- )
  CAT-AI !
  ENG-MAX-TASKS 0 DO
    I TK-BASE @ 0<> I TK-BASE 32 + @ CAT-AI @ = AND IF
      I TK-BASE 512 ERASE
    THEN
  LOOP
  0 CAT-AI @ EA-BASE 72 + ! ;

: ENG-SVC-AUTO ( eid el svc sl dat dl -- )
  SA-DL ! SA-DA ! SA-SL ! SA-SA ! SA-EL ! SA-EA !
  ENG-N-AUTOS @ 0 ?DO
    I EA-BASE 16 + @ ROM-STR SA-EA @ SA-EL @ STR= IF
      SA-SA @ SA-SL @ S" turn_on" STR= IF
        TRUE I EA-BASE 64 + !
        I FALSE SC-CID-A @ SC-CID-L @ SC-PID-A @ SC-PID-L @ SC-UID-A @ SC-UID-L @ ENG-SYNC-AUTO-ENT-FULL
      THEN
      SA-SA @ SA-SL @ S" turn_off" STR= IF
        FALSE I EA-BASE 64 + !
        TRUE SA-STOP !
        SA-DA @ SA-DL @ S" stop_actions" J-GET-BOOL IF SA-STOP ! ELSE DROP THEN
        SA-STOP @ IF I ENG-CANCEL-AUTO-TASKS THEN
        I FALSE SC-CID-A @ SC-CID-L @ SC-PID-A @ SC-PID-L @ SC-UID-A @ SC-UID-L @ ENG-SYNC-AUTO-ENT-FULL
      THEN
      SA-SA @ SA-SL @ S" toggle" STR= IF
        I EA-BASE 64 + @ 0= DUP I EA-BASE 64 + !
        0= IF I ENG-CANCEL-AUTO-TASKS THEN
        I FALSE SC-CID-A @ SC-CID-L @ SC-PID-A @ SC-PID-L @ SC-UID-A @ SC-UID-L @ ENG-SYNC-AUTO-ENT-FULL
      THEN
      SA-SA @ SA-SL @ S" trigger" STR= IF
        TRUE SA-SKIP !
        SA-DA @ SA-DL @ S" skip_condition" J-GET-BOOL IF SA-SKIP ! ELSE DROP THEN
        SC-CID-A @ SC-CID-L @ FA-SET-PID
        0 FA-SRC-L !
        SA-SKIP @ IF
          I 65535 TRUE ENG-FIRE-AUTO
        ELSE
          I 65535 ENG-CHECK-COND IF I 65535 TRUE ENG-FIRE-AUTO THEN
        THEN
      THEN
      UNLOOP EXIT
    THEN
  LOOP ;

: ENG-SVC-SCRIPT ( eid el svc sl dat dl -- )
  2DROP SA-SL ! SA-SA ! SA-EL ! SA-EA !
  ENG-N-AUTOS @ 0 ?DO
    I EA-BASE 16 + @ ROM-STR SA-EA @ SA-EL @ STR= IF
      SA-SA @ SA-SL @ S" turn_on" STR= IF
        TRUE FA-USE-CALLER !
        0 FA-SRC-L !
        I 65535 TRUE ENG-FIRE-AUTO
      ELSE SA-SA @ SA-SL @ S" turn_off" STR= IF
        I ENG-CANCEL-AUTO-TASKS
        I FALSE SC-CID-A @ SC-CID-L @ SC-PID-A @ SC-PID-L @ SC-UID-A @ SC-UID-L @ ENG-SYNC-AUTO-ENT-FULL
      ELSE SA-SA @ SA-SL @ S" toggle" STR= IF
        I EA-BASE 72 + @ 0> IF
          I ENG-CANCEL-AUTO-TASKS
          I FALSE SC-CID-A @ SC-CID-L @ SC-PID-A @ SC-PID-L @ SC-UID-A @ SC-UID-L @ ENG-SYNC-AUTO-ENT-FULL
        ELSE
          TRUE FA-USE-CALLER !
          0 FA-SRC-L !
          I 65535 TRUE ENG-FIRE-AUTO
        THEN
      THEN THEN THEN
      UNLOOP EXIT
    THEN
  LOOP ;

VARIABLE RLD-FOUND
64 BUFFER: RLD-ID  VARIABLE RLD-IDL
64 BUFFER: RLD-FN  VARIABLE RLD-FNL
: ENG-MARK-VANISHED-AUTOS ( -- )
  MAX-ENTITIES 0 DO
    I ENT-USED@ IF
      I ENT-ID-GET S" automation." PREFIX? IF
        FALSE RLD-FOUND !
        ENG-N-AUTOS @ 0 ?DO
          I EA-BASE 16 + @ ROM-STR J ENT-ID-GET STR= IF TRUE RLD-FOUND ! LEAVE THEN
        LOOP
        RLD-FOUND @ 0= IF
          I ENT-ST-GET S" unavailable" STR= 0= IF
            I ENT-ATTR-GET S" id" RLD-ID 63 J-GET-STR IF RLD-IDL ! ELSE DROP 0 RLD-IDL ! THEN
            I ENT-ATTR-GET S" friendly_name" RLD-FN 63 J-GET-STR IF RLD-FNL ! ELSE DROP 0 RLD-FNL ! THEN
            SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S
            S" restored" TRUE SB-TMP2 SB-KV-BOOL
            RLD-IDL @ 0> IF [CHAR] , SB-TMP2 SB-C S" id" RLD-ID RLD-IDL @ SB-TMP2 SB-KV-STR THEN
            RLD-FNL @ 0> IF [CHAR] , SB-TMP2 SB-C S" friendly_name" RLD-FN RLD-FNL @ SB-TMP2 SB-KV-STR THEN
            [CHAR] , SB-TMP2 SB-C S" supported_features" 0 SB-TMP2 SB-KV-INT
            S" }" SB-TMP2 SB-S
            ES-RESET-CTX
            I ENT-ID-GET ES-ID-L ! ES-ID-A !
            S" unavailable" ES-ST-L ! ES-ST-A !
            SB-TMP2 SB-STR ES-AT-L ! ES-AT-A !
            ENT-COMMIT DROP DROP DROP
          THEN
        THEN
      THEN
    THEN
  LOOP ;

: ENG-REMOVE-VANISHED-SCRIPTS ( -- )
  MAX-ENTITIES 0 DO
    I ENT-USED@ IF
      I ENT-ID-GET S" script." PREFIX? IF
        FALSE RLD-FOUND !
        ENG-N-AUTOS @ 0 ?DO
          I EA-BASE 16 + @ ROM-STR J ENT-ID-GET STR= IF TRUE RLD-FOUND ! LEAVE THEN
        LOOP
        RLD-FOUND @ 0= IF
          I ENT-ID-GET 0 0 ENT-REMOVE DROP
        THEN
      THEN
    THEN
  LOOP ;

: ENG-SVC-RELOAD ( dom dl -- )
  2DUP S" scene" STR= IF 2DROP ENG-CFG-A @ ENG-CFG-L @ LOAD-SCENES-YAML EXIT THEN
  2DUP S" input_boolean" STR= IF 2DROP ENG-CFG-A @ ENG-CFG-L @ RELOAD-INPUT-BOOL-YAML EXIT THEN
  2DUP S" input_number" STR= IF 2DROP ENG-CFG-A @ ENG-CFG-L @ RELOAD-INPUT-NUM-YAML EXIT THEN
  2DUP S" input_select" STR= IF 2DROP ENG-CFG-A @ ENG-CFG-L @ RELOAD-INPUT-SELECT-YAML EXIT THEN
  2DUP S" input_text" STR= IF 2DROP ENG-CFG-A @ ENG-CFG-L @ RELOAD-INPUT-TEXT-YAML EXIT THEN
  2DUP S" input_datetime" STR= IF 2DROP ENG-CFG-A @ ENG-CFG-L @ RELOAD-INPUT-DT-YAML EXIT THEN
  2DUP S" automation" STR= IF
    2DROP
    FALSE LR-BOOT? !
    0 ENG-N-AUTOS !  0 ENG-N-TRIGS !
    ENG-CFG-A @ ENG-CFG-L @ ENG-STO-A @ ENG-STO-L @ ENG-COMPILE-AND-LOAD
    TRUE LR-BOOT? !
    S" automation_reloaded" S" {}" SC-CID-A @ SC-CID-L @ SC-PID-A @ SC-PID-L @ SC-UID-A @ SC-UID-L @ EMIT-BUS-EVENT
    ENG-MARK-VANISHED-AUTOS
    EXIT
  THEN
  2DUP S" script" STR= IF
    2DROP
    FALSE LR-BOOT? !
    0 ENG-N-AUTOS !  0 ENG-N-TRIGS !
    ENG-CFG-A @ ENG-CFG-L @ ENG-STO-A @ ENG-STO-L @ ENG-COMPILE-AND-LOAD
    TRUE LR-BOOT? !
    ENG-REMOVE-VANISHED-SCRIPTS
    EXIT
  THEN
  2DROP
  FALSE LR-BOOT? !
  ENG-CFG-A @ ENG-CFG-L @ ENG-STO-A @ ENG-STO-L @ ENG-COMPILE-AND-LOAD
  TRUE LR-BOOT? ! ;
