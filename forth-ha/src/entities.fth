\ forth-ha/src/entities.fth — Home Assistant Entity State Store in Forth
\ Static 256-entity table (512 KiB), zero-malloc, exact HA timestamp & context semantics.

256 CONSTANT MAX-ENTITIES
2048 CONSTANT ENT-STRIDE

MAX-ENTITIES ENT-STRIDE * BUFFER: ENT-TABLE

\ Deferred hooks wired by http_ws.fth, services.fth, and engine.fth
VARIABLE HOOK-WS-BROADCAST      0 HOOK-WS-BROADCAST !
VARIABLE HOOK-ENGINE-STATE      0 HOOK-ENGINE-STATE !
VARIABLE HOOK-SVC-RECORD-IDX    0 HOOK-SVC-RECORD-IDX !

\ Default authenticated REST/WS user_id (normalized to "<user>" by oracle)
: HA-USER-ID ( -- addr u ) S" 01000000000000000000000000000001" ;

: ENT-BASE ( idx -- addr ) ENT-STRIDE * ENT-TABLE + ;
: ENT-USED@ ( idx -- flag ) ENT-BASE @ 0<> ;
: ENT-USED! ( flag idx -- ) ENT-BASE ! ;

: ENT-ID-GET ( idx -- a u ) ENT-BASE DUP 16 + SWAP 8 + @ ;
: ENT-ST-GET ( idx -- a u ) ENT-BASE DUP 152 + SWAP 144 + @ ;
: ENT-LC-GET ( idx -- a u ) ENT-BASE DUP 424 + SWAP 416 + @ ;
: ENT-LU-GET ( idx -- a u ) ENT-BASE DUP 472 + SWAP 464 + @ ;
: ENT-LR-GET ( idx -- a u ) ENT-BASE DUP 520 + SWAP 512 + @ ;
: ENT-CID-GET ( idx -- a u ) ENT-BASE DUP 568 + SWAP 560 + @ ;
: ENT-PID-GET ( idx -- a u ) ENT-BASE DUP 608 + SWAP 600 + @ ;
: ENT-UID-GET ( idx -- a u ) ENT-BASE DUP 648 + SWAP 640 + @ ;
: ENT-ATTR-GET ( idx -- a u ) ENT-BASE DUP 688 + SWAP 680 + @ ;

VARIABLE ECF-CAP  VARIABLE ECF-DOFF  VARIABLE ECF-LOFF  VARIABLE ECF-BASE
VARIABLE ECF-U    VARIABLE ECF-SRC
: ENT-COPY-FIELD ( src u base len-off data-off cap -- )
  ECF-CAP !  ECF-DOFF !  ECF-LOFF !  ECF-BASE !
  ECF-CAP @ MIN 0 MAX ECF-U !  ECF-SRC !
  ECF-U @ ECF-BASE @ ECF-LOFF @ + !
  ECF-U @ 0> IF
    ECF-SRC @ ECF-BASE @ ECF-DOFF @ + ECF-U @ CMOVE
  THEN ;

: ENT-ID!   ( a u idx -- ) ENT-BASE 8 16 127 ENT-COPY-FIELD ;
: ENT-ST!   ( a u idx -- ) ENT-BASE 144 152 255 ENT-COPY-FIELD ;
: ENT-LC!   ( a u idx -- ) ENT-BASE 416 424 39 ENT-COPY-FIELD ;
: ENT-LU!   ( a u idx -- ) ENT-BASE 464 472 39 ENT-COPY-FIELD ;
: ENT-LR!   ( a u idx -- ) ENT-BASE 512 520 39 ENT-COPY-FIELD ;
: ENT-CID!  ( a u idx -- ) ENT-BASE 560 568 31 ENT-COPY-FIELD ;
: ENT-PID!  ( a u idx -- ) ENT-BASE 600 608 31 ENT-COPY-FIELD ;
: ENT-UID!  ( a u idx -- ) ENT-BASE 640 648 31 ENT-COPY-FIELD ;
: ENT-ATTR! ( a u idx -- ) ENT-BASE 680 688 1350 ENT-COPY-FIELD ;

\ Count active entities
: ENT-COUNT ( -- n )
  0 MAX-ENTITIES 0 DO I ENT-USED@ IF 1+ THEN LOOP ;

\ Find entity by entity_id -> idx or -1
VARIABLE EF-A  VARIABLE EF-L
: ENT-FIND ( id u -- idx|-1 )
  EF-L ! EF-A !
  MAX-ENTITIES 0 DO
    I ENT-USED@ IF
      I ENT-ID-GET EF-A @ EF-L @ STR= IF I UNLOOP EXIT THEN
    THEN
  LOOP -1 ;

\ Allocate or reuse slot for entity_id -> idx or -1
: ENT-ALLOC ( id u -- idx|-1 )
  2DUP ENT-FIND DUP 0>= IF NIP NIP EXIT THEN DROP
  MAX-ENTITIES 0 DO
    I ENT-USED@ 0= IF
      I ENT-BASE ENT-STRIDE ERASE
      TRUE I ENT-USED!
      I ENT-ID!
      S" {}" I ENT-ATTR!
      I UNLOOP EXIT
    THEN
  LOOP
  2DROP -1 ;

\ Serialize one entity state JSON object into StrBuf
VARIABLE SER-IDX  VARIABLE SER-SB
: ENT-SERIALIZE ( idx sb -- )
  SER-SB ! SER-IDX !
  [CHAR] { SER-SB @ SB-C
  S" entity_id" SER-IDX @ ENT-ID-GET SER-SB @ SB-KV-STR
  [CHAR] , SER-SB @ SB-C
  S" state" SER-IDX @ ENT-ST-GET SER-SB @ SB-KV-STR
  [CHAR] , SER-SB @ SB-C
  S" attributes" SER-IDX @ ENT-ATTR-GET
  DUP 0= IF 2DROP S" {}" THEN SER-SB @ SB-KV-RAW
  [CHAR] , SER-SB @ SB-C
  S" last_changed" SER-IDX @ ENT-LC-GET SER-SB @ SB-KV-STR
  [CHAR] , SER-SB @ SB-C
  S" last_reported" SER-IDX @ ENT-LR-GET SER-SB @ SB-KV-STR
  [CHAR] , SER-SB @ SB-C
  S" last_updated" SER-IDX @ ENT-LU-GET SER-SB @ SB-KV-STR
  [CHAR] , SER-SB @ SB-C
  S" context" SER-SB @ SB-JSTR S" :{" SER-SB @ SB-S
  S" id" SER-IDX @ ENT-CID-GET SER-SB @ SB-KV-STR
  [CHAR] , SER-SB @ SB-C
  S" parent_id" SER-SB @ SB-JSTR [CHAR] : SER-SB @ SB-C
  SER-IDX @ ENT-PID-GET DUP 0> IF SER-SB @ SB-JSTR ELSE 2DROP S" null" SER-SB @ SB-S THEN
  [CHAR] , SER-SB @ SB-C
  S" user_id" SER-SB @ SB-JSTR [CHAR] : SER-SB @ SB-C
  SER-IDX @ ENT-UID-GET DUP 0> IF SER-SB @ SB-JSTR ELSE 2DROP S" null" SER-SB @ SB-S THEN
  S" }}" SER-SB @ SB-S ;

\ Emit an event JSON payload (inner "event" object) and call HOOK-WS-BROADCAST
\ ( etype eu data-json du cid cu pid pu uid uu -- )
40 BUFFER: EVT-TS-BUF
VARIABLE EV-EA  VARIABLE EV-EL  VARIABLE EV-DA  VARIABLE EV-DL
VARIABLE EV-CA  VARIABLE EV-CL  VARIABLE EV-PA  VARIABLE EV-PL
VARIABLE EV-UA  VARIABLE EV-UL

VARIABLE EV-OA  VARIABLE EV-OL
32 BUFFER: LAST-EVT-CID
VARIABLE LAST-EVT-CID-L   0 LAST-EVT-CID-L !

: EMIT-BUS-EVENT-ORIG ( et eu data du cid cu pid pu uid uu orig ol -- )
  EV-OL ! EV-OA !
  EV-UL ! EV-UA !  EV-PL ! EV-PA !  EV-CL ! EV-CA !
  EV-DL ! EV-DA !  EV-EL ! EV-EA !
  EV-CL @ 31 MIN DUP LAST-EVT-CID-L ! EV-CA @ LAST-EVT-CID ROT CMOVE
  HOOK-WS-BROADCAST @ 0= IF EXIT THEN
  SB-EVT-OUT SB-RESET
  [CHAR] { SB-EVT-OUT SB-C
  S" event_type" EV-EA @ EV-EL @ SB-EVT-OUT SB-KV-STR
  [CHAR] , SB-EVT-OUT SB-C
  S" data" EV-DA @ EV-DL @ SB-EVT-OUT SB-KV-RAW
  [CHAR] , SB-EVT-OUT SB-C
  S" origin" EV-OA @ EV-OL @ SB-EVT-OUT SB-KV-STR
  [CHAR] , SB-EVT-OUT SB-C
  S" time_fired" EVT-TS-BUF 40 NOW-UTC EVT-TS-BUF SWAP SB-EVT-OUT SB-KV-STR
  [CHAR] , SB-EVT-OUT SB-C
  S" context" SB-EVT-OUT SB-JSTR S" :{" SB-EVT-OUT SB-S
  S" id" EV-CA @ EV-CL @ SB-EVT-OUT SB-KV-STR
  [CHAR] , SB-EVT-OUT SB-C
  S" parent_id" SB-EVT-OUT SB-JSTR [CHAR] : SB-EVT-OUT SB-C
  EV-PL @ 0> IF EV-PA @ EV-PL @ SB-EVT-OUT SB-JSTR ELSE S" null" SB-EVT-OUT SB-S THEN
  [CHAR] , SB-EVT-OUT SB-C
  S" user_id" SB-EVT-OUT SB-JSTR [CHAR] : SB-EVT-OUT SB-C
  EV-UL @ 0> IF EV-UA @ EV-UL @ SB-EVT-OUT SB-JSTR ELSE S" null" SB-EVT-OUT SB-S THEN
  S" }}" SB-EVT-OUT SB-S
  EV-EA @ EV-EL @ SB-EVT-OUT SB-STR HOOK-WS-BROADCAST @ EXECUTE ;

: EMIT-BUS-EVENT ( et eu data du cid cu pid pu uid uu -- )
  S" LOCAL" EMIT-BUS-EVENT-ORIG ;

\ Scratch buffers for old_state / new_state snapshots during ENT-SET / ENT-REMOVE
2048 DEF-SB SB-OLD-ST
2048 DEF-SB SB-NEW-ST
4096 DEF-SB SB-SC-DATA
264 BUFFER: OLD-ST-VAL
VARIABLE OLD-ST-LEN
40 BUFFER: NOW-TS-BUF
VARIABLE NOW-TS-LEN
32 BUFFER: GEN-CID-BUF

\ ENT-SET-FULL: set/update entity state & attributes with exact HA semantics.
\ Arguments passed via variables (clean, zero stack juggling!)
VARIABLE ES-ID-A    VARIABLE ES-ID-L
VARIABLE ES-ST-A    VARIABLE ES-ST-L
VARIABLE ES-AT-A    VARIABLE ES-AT-L
VARIABLE ES-CID-A   VARIABLE ES-CID-L
VARIABLE ES-PID-A   VARIABLE ES-PID-L
VARIABLE ES-UID-A   VARIABLE ES-UID-L
VARIABLE ES-FORCE   VARIABLE ES-SILENT  \ ES-SILENT=true suppresses events (restore)
VARIABLE ES-IDX     VARIABLE ES-CREATED
VARIABLE ES-ST-CHG  VARIABLE ES-AT-CHG

: ES-RESET-CTX ( -- )
  0 ES-CID-L !  0 ES-PID-L !  0 ES-UID-L !
  FALSE ES-FORCE !  FALSE ES-SILENT ! ;

: ENT-COMMIT ( -- idx created? changed? )
  \ Ensure context id exists
  ES-CID-L @ 0= IF
    GEN-CID-BUF SYS-RAND-ULID ES-CID-L !
    GEN-CID-BUF ES-CID-A !
  THEN
  \ Current timestamp
  NOW-TS-BUF 40 NOW-UTC NOW-TS-LEN !
  \ Lookup or allocate
  ES-ID-A @ ES-ID-L @ ENT-FIND DUP 0< IF
    DROP ES-ID-A @ ES-ID-L @ ENT-ALLOC DUP 0< IF
      -1 FALSE FALSE EXIT
    THEN
    ES-IDX !  TRUE ES-CREATED !
    SB-OLD-ST SB-RESET S" null" SB-OLD-ST SB-S
    0 OLD-ST-LEN !
    TRUE ES-ST-CHG !  TRUE ES-AT-CHG !
  ELSE
    ES-IDX !  FALSE ES-CREATED !
    SB-OLD-ST SB-RESET ES-IDX @ SB-OLD-ST ENT-SERIALIZE
    \ Save old state string for engine hook
    ES-IDX @ ENT-ST-GET 255 MIN DUP OLD-ST-LEN ! OLD-ST-VAL SWAP CMOVE
    ES-IDX @ ENT-ST-GET ES-ST-A @ ES-ST-L @ STR= 0= ES-ST-CHG !
    ES-IDX @ ENT-ATTR-GET ES-AT-A @ ES-AT-L @ STR= 0= ES-AT-CHG !
  THEN
  ES-CREATED @ ES-ST-CHG @ OR ES-AT-CHG @ OR ES-FORCE @ OR IF
    NOW-TS-BUF NOW-TS-LEN @ ES-IDX @ ENT-LR!
    ES-ST-A @ ES-ST-L @ ES-IDX @ ENT-ST!
    ES-AT-L @ 0> IF ES-AT-A @ ES-AT-L @ ELSE S" {}" THEN ES-IDX @ ENT-ATTR!
    ES-CID-A @ ES-CID-L @ ES-IDX @ ENT-CID!
    ES-PID-A @ ES-PID-L @ ES-IDX @ ENT-PID!
    ES-UID-A @ ES-UID-L @ ES-IDX @ ENT-UID!
    NOW-TS-BUF NOW-TS-LEN @ ES-IDX @ ENT-LU!
    ES-CREATED @ ES-ST-CHG @ OR ES-FORCE @ OR IF
      NOW-TS-BUF NOW-TS-LEN @ ES-IDX @ ENT-LC!
    THEN
    \ Record for service response if active
    HOOK-SVC-RECORD-IDX @ 0<> IF
      ES-IDX @ HOOK-SVC-RECORD-IDX @ EXECUTE
    THEN
    \ Emit state_changed event unless silent
    ES-SILENT @ 0= IF
      SB-NEW-ST SB-RESET ES-IDX @ SB-NEW-ST ENT-SERIALIZE
      SB-SC-DATA SB-RESET
      [CHAR] { SB-SC-DATA SB-C
      S" entity_id" ES-ID-A @ ES-ID-L @ SB-SC-DATA SB-KV-STR
      [CHAR] , SB-SC-DATA SB-C
      S" old_state" SB-OLD-ST SB-STR SB-SC-DATA SB-KV-RAW
      [CHAR] , SB-SC-DATA SB-C
      S" new_state" SB-NEW-ST SB-STR SB-SC-DATA SB-KV-RAW
      [CHAR] } SB-SC-DATA SB-C
      S" state_changed" SB-SC-DATA SB-STR
      ES-CID-A @ ES-CID-L @ ES-PID-A @ ES-PID-L @ ES-UID-A @ ES-UID-L @
      EMIT-BUS-EVENT
      \ Notify automation engine of state transition
      HOOK-ENGINE-STATE @ 0<> IF
        ES-ID-A @ ES-ID-L @
        OLD-ST-VAL OLD-ST-LEN @
        ES-ST-A @ ES-ST-L @
        ES-CREATED @
        HOOK-ENGINE-STATE @ EXECUTE
      THEN
    THEN
    ES-IDX @ ES-CREATED @ TRUE EXIT
  THEN
  ES-IDX @ FALSE FALSE ;

\ Helper to set entity simply: ( id u st su attrs au uid uu -- idx created? changed? )
: ENT-SET-SIMPLE ( id u st su attrs au uid uu -- idx created? changed? )
  ES-RESET-CTX
  ES-UID-L ! ES-UID-A !
  ES-AT-L ! ES-AT-A !
  ES-ST-L ! ES-ST-A !
  ES-ID-L ! ES-ID-A !
  ENT-COMMIT ;

\ Remove an entity and emit state_changed with new_state: null
VARIABLE ER-IDX  VARIABLE ER-UA  VARIABLE ER-UL
: ENT-REMOVE ( id u uid uu -- removed? )
  ER-UL ! ER-UA !
  ENT-FIND DUP 0< IF DROP FALSE EXIT THEN
  ER-IDX !
  SB-OLD-ST SB-RESET ER-IDX @ SB-OLD-ST ENT-SERIALIZE
  ER-IDX @ ENT-ST-GET 255 MIN DUP OLD-ST-LEN ! OLD-ST-VAL SWAP CMOVE
  GEN-CID-BUF SYS-RAND-ULID
  SB-SC-DATA SB-RESET
  [CHAR] { SB-SC-DATA SB-C
  S" entity_id" ER-IDX @ ENT-ID-GET SB-SC-DATA SB-KV-STR
  [CHAR] , SB-SC-DATA SB-C
  S" old_state" SB-OLD-ST SB-STR SB-SC-DATA SB-KV-RAW
  [CHAR] , SB-SC-DATA SB-C
  S" new_state" S" null" SB-SC-DATA SB-KV-RAW
  [CHAR] } SB-SC-DATA SB-C
  \ Mark unused BEFORE hooks so engine sees entity removed
  ER-IDX @ ENT-ID-GET SCRATCH-D SWAP 127 MIN DUP >R CMOVE R> ( id_len )
  FALSE ER-IDX @ ENT-USED!
  >R
  S" state_changed" SB-SC-DATA SB-STR
  GEN-CID-BUF 26 0 0 ER-UA @ ER-UL @
  EMIT-BUS-EVENT
  R>
  HOOK-ENGINE-STATE @ 0<> IF
    SCRATCH-D SWAP OLD-ST-VAL OLD-ST-LEN @ 0 0 FALSE
    HOOK-ENGINE-STATE @ EXECUTE
  ELSE DROP THEN
  TRUE ;

\ Serialize ALL active entities as a JSON array into sb (sorted? HA returns list)
VARIABLE EALL-SB  VARIABLE EALL-CNT
: ENT-SERIALIZE-ALL ( sb -- )
  EALL-SB !  0 EALL-CNT !
  [CHAR] [ EALL-SB @ SB-C
  MAX-ENTITIES 0 DO
    I ENT-USED@ IF
      EALL-CNT @ 0> IF [CHAR] , EALL-SB @ SB-C THEN
      1 EALL-CNT +!
      I EALL-SB @ ENT-SERIALIZE
    THEN
  LOOP
  [CHAR] ] EALL-SB @ SB-C ;

\ ---- Flat State Persistence (for restart_* scenarios) ----
\ Format per line: entity_id\tstate\tattrs_json\tlc\tlu\tlr\tcid\tuid\n
131072 DEF-SB SB-PERSIST

: ENT-SAVE-FILE ( path u -- ok )
  SB-PERSIST SB-RESET
  MAX-ENTITIES 0 DO
    I ENT-USED@ IF
      I ENT-ID-GET SB-PERSIST SB-S   CH-TAB SB-PERSIST SB-C
      I ENT-ST-GET SB-PERSIST SB-S   CH-TAB SB-PERSIST SB-C
      I ENT-ATTR-GET SB-PERSIST SB-S CH-TAB SB-PERSIST SB-C
      I ENT-LC-GET SB-PERSIST SB-S   CH-TAB SB-PERSIST SB-C
      I ENT-LU-GET SB-PERSIST SB-S   CH-TAB SB-PERSIST SB-C
      I ENT-LR-GET SB-PERSIST SB-S   CH-TAB SB-PERSIST SB-C
      I ENT-CID-GET SB-PERSIST SB-S  CH-TAB SB-PERSIST SB-C
      I ENT-UID-GET SB-PERSIST SB-S  CH-LF  SB-PERSIST SB-C
    THEN
  LOOP
  SB-PERSIST SB-STR SYS-FILE-WRITE ;

\ Restored-from-disk flag per entity (cleared once live discovery/engine claims it)
MAX-ENTITIES BUFFER: ENT-REST-FLG
: ENT-REST@ ( idx -- f ) ENT-REST-FLG + C@ 0<> ;
: ENT-REST! ( f idx -- ) >R IF 1 ELSE 0 THEN R> ENT-REST-FLG + C! ;

\ Load persisted states silently (does not emit state_changed during boot)
131072 BUFFER: LOAD-BUF
VARIABLE EL-P  VARIABLE EL-L  VARIABLE EL-LA  VARIABLE EL-LL
VARIABLE EL-F0A VARIABLE EL-F0L  VARIABLE EL-F1A VARIABLE EL-F1L
VARIABLE EL-F2A VARIABLE EL-F2L  VARIABLE EL-F3A VARIABLE EL-F3L
VARIABLE EL-F4A VARIABLE EL-F4L  VARIABLE EL-F5A VARIABLE EL-F5L
VARIABLE EL-F6A VARIABLE EL-F6L  VARIABLE EL-F7A VARIABLE EL-F7L
VARIABLE EL-IDX

: EL-NEXT-TAB ( -- fa fl )
  EL-LA @ EL-LL @ CH-TAB STR-FIND-CH
  DUP 0< IF
    DROP EL-LA @ EL-LL @ 0 EL-LL !
  ELSE
    EL-LA @ OVER ( idx fa fl )
    ROT 1+ DUP EL-LA +! NEGATE EL-LL +!
  THEN ;

: ENT-LOAD-FILE ( path u -- count )
  ENT-REST-FLG MAX-ENTITIES ERASE
  LOAD-BUF 131072 SYS-FILE-READ
  DUP 0<= IF DROP 0 EXIT THEN
  EL-L !  LOAD-BUF EL-P !
  0 >R
  BEGIN EL-L @ 0> WHILE
    EL-P @ EL-L @ CH-LF STR-FIND-CH
    DUP 0< IF
      DROP EL-P @ EL-LA !  EL-L @ EL-LL !  0 EL-L !
    ELSE
      DUP EL-LL !  EL-P @ EL-LA !
      1+ DUP EL-P +! NEGATE EL-L +!
    THEN
    EL-LL @ 0> IF
      EL-NEXT-TAB EL-F0L ! EL-F0A !
      EL-NEXT-TAB EL-F1L ! EL-F1A !
      EL-NEXT-TAB EL-F2L ! EL-F2A !
      EL-NEXT-TAB EL-F3L ! EL-F3A !
      EL-NEXT-TAB EL-F4L ! EL-F4A !
      EL-NEXT-TAB EL-F5L ! EL-F5A !
      EL-NEXT-TAB EL-F6L ! EL-F6A !
      EL-NEXT-TAB EL-F7L ! EL-F7A !
      EL-F0L @ 0> IF
        EL-F0A @ EL-F0L @ ENT-ALLOC DUP 0>= IF
          EL-IDX !
          TRUE EL-IDX @ ENT-REST!
          EL-F1A @ EL-F1L @ EL-IDX @ ENT-ST!
          EL-F2L @ 0> IF EL-F2A @ EL-F2L @ ELSE S" {}" THEN EL-IDX @ ENT-ATTR!
          EL-F3A @ EL-F3L @ EL-IDX @ ENT-LC!
          EL-F4A @ EL-F4L @ EL-IDX @ ENT-LU!
          EL-F5A @ EL-F5L @ EL-IDX @ ENT-LR!
          EL-F6A @ EL-F6L @ EL-IDX @ ENT-CID!
          EL-F7A @ EL-F7L @ EL-IDX @ ENT-UID!
          R> 1+ >R
        ELSE DROP THEN
      THEN
    THEN
  REPEAT
  R> ;

\ ---- Debounced Entity Registry Persistence (forth_registry.dat) ----
\ Tracks MQTT entities with unique_id so SIGKILL after debounced save restores them
\ as state="unavailable", restored=true, supported_features=0 (matching HA entity_registry).
VARIABLE REG-DIRTY       FALSE REG-DIRTY !
VARIABLE REG-SAVE-TICKS  0 REG-SAVE-TICKS !
VARIABLE HOOK-REG-SAVE   0 HOOK-REG-SAVE !

: REG-MARK-DIRTY ( -- )
  REG-DIRTY @ 0= IF
    TRUE REG-DIRTY !
    1200 REG-SAVE-TICKS !  \ ~6s debounce at 5ms poll ticks (matches HA delayed save)
  THEN ;

128 BUFFER: RG-FN-BUF   VARIABLE RG-FN-L
: REG-LOAD-FILE ( path u -- count )
  LOAD-BUF 131072 SYS-FILE-READ
  DUP 0<= IF DROP 0 EXIT THEN
  EL-L ! LOAD-BUF EL-P !
  0 >R
  BEGIN EL-L @ 0> WHILE
    EL-P @ EL-L @ CH-LF STR-FIND-CH
    DUP 0< IF
      DROP EL-P @ EL-LA !  EL-L @ EL-LL !  0 EL-L !
    ELSE
      DUP EL-LL !  EL-P @ EL-LA !
      1+ DUP EL-P +! NEGATE EL-L +!
    THEN
    EL-LL @ 0> IF
      EL-NEXT-TAB EL-F0L ! EL-F0A !
      EL-NEXT-TAB EL-F1L ! EL-F1A !
      EL-F0L @ 0> IF
        EL-F0A @ EL-F0L @ ENT-FIND 0< IF
          SB-TMP2 SB-RESET S" {" SB-TMP2 SB-S
          EL-F1L @ 0> IF
            S" friendly_name" EL-F1A @ EL-F1L @ SB-TMP2 SB-KV-STR
            [CHAR] , SB-TMP2 SB-C
          THEN
          S" restored" TRUE SB-TMP2 SB-KV-BOOL
          [CHAR] , SB-TMP2 SB-C
          S" supported_features" 0 SB-TMP2 SB-KV-INT
          S" }" SB-TMP2 SB-S
          ES-RESET-CTX  TRUE ES-SILENT !
          EL-F0A @ EL-F0L @ ES-ID-L ! ES-ID-A !
          S" unavailable" ES-ST-L ! ES-ST-A !
          SB-TMP2 SB-STR ES-AT-L ! ES-AT-A !
          ENT-COMMIT DROP DROP DUP 0>= IF
            TRUE SWAP ENT-REST!
            R> 1+ >R
          ELSE DROP THEN
        THEN
      THEN
    THEN
  REPEAT
  R> ;
