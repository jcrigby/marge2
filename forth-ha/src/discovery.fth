\ forth-ha/src/discovery.fth — Pure Forth Home Assistant MQTT Discovery & Value Templates
\ Supports all 10 HA MQTT domains: sensor, binary_sensor, switch, light, number,
\ select, button, fan, cover, climate + abbreviations, ~ base topic, availability,
\ json_attributes_topic, optimistic mode, and common Jinja value_template expressions.

 1 CONSTANT DOM-SENSOR
 2 CONSTANT DOM-BINSENS
 3 CONSTANT DOM-SWITCH
 4 CONSTANT DOM-LIGHT
 5 CONSTANT DOM-NUMBER
 6 CONSTANT DOM-SELECT
 7 CONSTANT DOM-BUTTON
 8 CONSTANT DOM-FAN
 9 CONSTANT DOM-COVER
10 CONSTANT DOM-CLIMATE

 1 CONSTANT DF-OPTIMISTIC
 2 CONSTANT DF-FORCE-UPD
 4 CONSTANT DF-HAS-AVAIL
 8 CONSTANT DF-IS-AVAIL
16 CONSTANT DF-LIGHT-JSON
32 CONSTANT DF-RETAIN-CMD
64 CONSTANT DF-DATE-CLS
128 CONSTANT DF-NUM-SENSOR
256 CONSTANT DF-LIGHT-TPL
VARIABLE VS-SEP

128 CONSTANT MAX-MDESC
2048 CONSTANT MD-STRIDE
MAX-MDESC MD-STRIDE * BUFFER: MD-TABLE
MAX-MDESC 128 * BUFFER: MD-PEND-ST
CREATE MD-PEND-LEN MAX-MDESC CELLS ALLOT
MAX-MDESC 32 * BUFFER: MD-CMD-CID
CREATE MD-CMD-CIDL MAX-MDESC CELLS ALLOT
MAX-MDESC 32 * BUFFER: MD-CMD-PID
CREATE MD-CMD-PIDL MAX-MDESC CELLS ALLOT
MAX-MDESC 32 * BUFFER: MD-CMD-UID
CREATE MD-CMD-UIDL MAX-MDESC CELLS ALLOT
CREATE MD-CMD-NS   MAX-MDESC CELLS ALLOT
MAX-MDESC 32 * BUFFER: MD-STON-BUF
CREATE MD-STON-LEN MAX-MDESC CELLS ALLOT
MAX-MDESC 32 * BUFFER: MD-STOFF-BUF
CREATE MD-STOFF-LEN MAX-MDESC CELLS ALLOT
VARIABLE DD-BLEN  VARIABLE DD-N

: MD-STON  ( i -- a u ) DUP 32 * MD-STON-BUF + SWAP CELLS MD-STON-LEN + @ ;
: MD-STOFF ( i -- a u ) DUP 32 * MD-STOFF-BUF + SWAP CELLS MD-STOFF-LEN + @ ;
: MD-STON!  ( a u i -- ) >R 31 MIN DUP R@ CELLS MD-STON-LEN + ! R> 32 * MD-STON-BUF + SWAP CMOVE ;
: MD-STOFF! ( a u i -- ) >R 31 MIN DUP R@ CELLS MD-STOFF-LEN + ! R> 32 * MD-STOFF-BUF + SWAP CMOVE ;

VARIABLE MCC-I
: MD-SET-CMD-CTX ( cid cl pid pl uid ul md-idx -- )
  MCC-I !
  31 MIN DUP MCC-I @ CELLS MD-CMD-UIDL + !
  MCC-I @ 32 * MD-CMD-UID + SWAP CMOVE
  31 MIN DUP MCC-I @ CELLS MD-CMD-PIDL + !
  MCC-I @ 32 * MD-CMD-PID + SWAP CMOVE
  31 MIN DUP MCC-I @ CELLS MD-CMD-CIDL + !
  MCC-I @ 32 * MD-CMD-CID + SWAP CMOVE
  SYS-NOW-NS MCC-I @ CELLS MD-CMD-NS + ! ;

\ Slot field offsets (total <= 2048 bytes):
\   +0    used (cell)
\   +8    dom (cell)
\   +16   flags (cell)
\   +24   qos (cell)
\   +32   bri_scale (cell)
\   +40   bri_val (cell)
\   +48   pos_val (cell)
\   +56   pct_val (cell)
\   +64   min_milli (cell)
\   +72   max_milli (cell)
\   +80   step_milli (cell)
\   +88   eid_len, +96 eid[120]
\   +216  uid_len, +224 uid[88]
\   +312  dtop_len, +320 dtop[120]
\   +440  stop_len, +448 stop[120]
\   +568  ctop_len, +576 ctop[120]
\   +696  atop_len, +704 atop[120]
\   +824  jtop_len, +832 jtop[120]
\   +952  vtpl_len, +960 vtpl[184]
\   +1144 pon_len, +1152 pon[32]
\   +1184 poff_len, +1192 poff[32]
\   +1224 pav_len, +1232 pav[32]
\   +1264 pnav_len, +1272 pnav[32]
\   +1304 popen_len, +1312 popen[32]
\   +1344 pcls_len, +1352 pcls[32]
\   +1384 pstop_len, +1392 pstop[32]
\   +1424 bcmd_len, +1432 bcmd[96]
\   +1528 bstat_len, +1536 bstat[96]
\   +1632 attrs_len, +1640 attrs[400]

: MD-BASE ( idx -- addr ) MD-STRIDE * MD-TABLE + ;
: MD-USED@ ( idx -- f ) MD-BASE @ 0<> ;
: MD-USED! ( f idx -- ) MD-BASE ! ;
: MD-DOM@  ( idx -- d ) MD-BASE 8 + @ ;
: MD-DOM!  ( d idx -- ) MD-BASE 8 + ! ;
: MD-FLG@  ( idx -- f ) MD-BASE 16 + @ ;
: MD-FLG!  ( f idx -- ) MD-BASE 16 + ! ;
: MD-QOS@  ( idx -- q ) MD-BASE 24 + @ ;
: MD-QOS!  ( q idx -- ) MD-BASE 24 + ! ;
: MD-BSCL@ ( idx -- n ) MD-BASE 32 + @ ;
: MD-BSCL! ( n idx -- ) MD-BASE 32 + ! ;
: MD-BVAL@ ( idx -- n ) MD-BASE 40 + @ ;
: MD-BVAL! ( n idx -- ) MD-BASE 40 + ! ;
: MD-POS@  ( idx -- n ) MD-BASE 48 + @ ;
: MD-POS!  ( n idx -- ) MD-BASE 48 + ! ;
: MD-PCT@  ( idx -- n ) MD-BASE 56 + @ ;
: MD-PCT!  ( n idx -- ) MD-BASE 56 + ! ;

: MD-FGET ( idx loff doff -- a u )
  >R >R MD-BASE R> OVER + @ SWAP R> + SWAP ;

: MD-EID   ( idx -- a u ) 88 96 MD-FGET ;
: MD-UID   ( idx -- a u ) 216 224 MD-FGET ;
: MD-DTOP  ( idx -- a u ) 312 320 MD-FGET ;
: MD-STOP  ( idx -- a u ) 440 448 MD-FGET ;
: MD-CTOP  ( idx -- a u ) 568 576 MD-FGET ;
: MD-ATOP  ( idx -- a u ) 696 704 MD-FGET ;
: MD-JTOP  ( idx -- a u ) 824 832 MD-FGET ;
: MD-VTPL  ( idx -- a u ) 952 960 MD-FGET ;
: MD-PON   ( idx -- a u ) 1144 1152 MD-FGET ;
: MD-POFF  ( idx -- a u ) 1184 1192 MD-FGET ;
: MD-PAV   ( idx -- a u ) 1224 1232 MD-FGET ;
: MD-PNAV  ( idx -- a u ) 1264 1272 MD-FGET ;
: MD-POPEN ( idx -- a u ) 1304 1312 MD-FGET ;
: MD-PCLS  ( idx -- a u ) 1344 1352 MD-FGET ;
: MD-PSTOP ( idx -- a u ) 1384 1392 MD-FGET ;
: MD-BCMD  ( idx -- a u ) 1424 1432 MD-FGET ;
: MD-BSTAT ( idx -- a u ) 1528 1536 MD-FGET ;
: MD-ATTRS ( idx -- a u ) 1632 1640 MD-FGET ;

: MD-EID!   ( a u idx -- ) MD-BASE 88 96 119 ENT-COPY-FIELD ;
: MD-UID!   ( a u idx -- ) MD-BASE 216 224 87 ENT-COPY-FIELD ;
: MD-DTOP!  ( a u idx -- ) MD-BASE 312 320 119 ENT-COPY-FIELD ;
: MD-STOP!  ( a u idx -- ) MD-BASE 440 448 119 ENT-COPY-FIELD ;
: MD-CTOP!  ( a u idx -- ) MD-BASE 568 576 119 ENT-COPY-FIELD ;
: MD-ATOP!  ( a u idx -- ) MD-BASE 696 704 119 ENT-COPY-FIELD ;
: MD-JTOP!  ( a u idx -- ) MD-BASE 824 832 119 ENT-COPY-FIELD ;
: MD-VTPL!  ( a u idx -- ) MD-BASE 952 960 183 ENT-COPY-FIELD ;
: MD-PON!   ( a u idx -- ) MD-BASE 1144 1152 31 ENT-COPY-FIELD ;
: MD-POFF!  ( a u idx -- ) MD-BASE 1184 1192 31 ENT-COPY-FIELD ;
: MD-PAV!   ( a u idx -- ) MD-BASE 1224 1232 31 ENT-COPY-FIELD ;
: MD-PNAV!  ( a u idx -- ) MD-BASE 1264 1272 31 ENT-COPY-FIELD ;
: MD-POPEN! ( a u idx -- ) MD-BASE 1304 1312 31 ENT-COPY-FIELD ;
: MD-PCLS!  ( a u idx -- ) MD-BASE 1344 1352 31 ENT-COPY-FIELD ;
: MD-PSTOP! ( a u idx -- ) MD-BASE 1384 1392 31 ENT-COPY-FIELD ;
: MD-BCMD!  ( a u idx -- ) MD-BASE 1424 1432 95 ENT-COPY-FIELD ;
: MD-BSTAT! ( a u idx -- ) MD-BASE 1528 1536 95 ENT-COPY-FIELD ;
: MD-ATTRS! ( a u idx -- ) MD-BASE 1632 1640 399 ENT-COPY-FIELD ;

: DOM-NAME ( dom -- a u )
  DUP DOM-SENSOR  = IF DROP S" sensor" EXIT THEN
  DUP DOM-BINSENS = IF DROP S" binary_sensor" EXIT THEN
  DUP DOM-SWITCH  = IF DROP S" switch" EXIT THEN
  DUP DOM-LIGHT   = IF DROP S" light" EXIT THEN
  DUP DOM-NUMBER  = IF DROP S" number" EXIT THEN
  DUP DOM-SELECT  = IF DROP S" select" EXIT THEN
  DUP DOM-BUTTON  = IF DROP S" button" EXIT THEN
  DUP DOM-FAN     = IF DROP S" fan" EXIT THEN
  DUP DOM-COVER   = IF DROP S" cover" EXIT THEN
  DUP DOM-CLIMATE = IF DROP S" climate" EXIT THEN
  DROP S" sensor" ;

: PARSE-DOM ( a u -- dom|0 )
  2DUP S" sensor" STR= IF 2DROP DOM-SENSOR EXIT THEN
  2DUP S" binary_sensor" STR= IF 2DROP DOM-BINSENS EXIT THEN
  2DUP S" switch" STR= IF 2DROP DOM-SWITCH EXIT THEN
  2DUP S" light" STR= IF 2DROP DOM-LIGHT EXIT THEN
  2DUP S" number" STR= IF 2DROP DOM-NUMBER EXIT THEN
  2DUP S" select" STR= IF 2DROP DOM-SELECT EXIT THEN
  2DUP S" button" STR= IF 2DROP DOM-BUTTON EXIT THEN
  2DUP S" fan" STR= IF 2DROP DOM-FAN EXIT THEN
  2DUP S" cover" STR= IF 2DROP DOM-COVER EXIT THEN
  2DUP S" climate" STR= IF 2DROP DOM-CLIMATE EXIT THEN
  2DROP 0 ;

\ Lookup descriptor by entity_id, unique_id, or discovery topic
VARIABLE MDF-A  VARIABLE MDF-L
: MD-FIND-EID ( a u -- idx|-1 )
  MDF-L ! MDF-A !
  MAX-MDESC 0 DO
    I MD-USED@ IF I MD-EID MDF-A @ MDF-L @ STR= IF I UNLOOP EXIT THEN THEN
  LOOP -1 ;

: MD-FIND-DTOP ( a u -- idx|-1 )
  MDF-L ! MDF-A !
  MAX-MDESC 0 DO
    I MD-USED@ IF I MD-DTOP MDF-A @ MDF-L @ STR= IF I UNLOOP EXIT THEN THEN
  LOOP -1 ;

: MD-FIND-UID ( a u -- idx|-1 )
  MDF-L ! MDF-A !
  MDF-L @ 0<= IF -1 EXIT THEN
  MAX-MDESC 0 DO
    I MD-USED@ IF I MD-UID MDF-A @ MDF-L @ STR= IF I UNLOOP EXIT THEN THEN
  LOOP -1 ;

: MD-ALLOC ( -- idx|-1 )
  MAX-MDESC 0 DO
    I MD-USED@ 0= IF
      I MD-BASE MD-STRIDE ERASE
      TRUE I MD-USED!
      I UNLOOP EXIT
    THEN
  LOOP -1 ;

\ ---- Value Template Evaluator (pure Forth) ----
\ Supports:
\   {{ value }}
\   {{ value_json.a.b }} / {{ value_json['a']['b'] }} / {{ value_json["a"] }}
\   filters: | float, | float(D), | int, | int(D), | round(N), | default(D), | lower, | upper
\   basic: {{ ... if value_json.x is defined else ... }}
256 BUFFER: VT-PATH-BUF
VARIABLE VT-PLEN
256 BUFFER: VT-VAL-BUF
VARIABLE VT-VLEN
VARIABLE VT-FOUND
VARIABLE VT-DEF-A  VARIABLE VT-DEF-L
VARIABLE VT-HAS-DEF
VARIABLE VT-FLT-MODE   \ 0=raw, 1=float, 2=int, 3=round
VARIABLE VT-ROUND-N
VARIABLE VT-CASE-MODE  \ 0=none, 1=lower, 2=upper
VARIABLE VT-PAY-A  VARIABLE VT-PAY-L
VARIABLE VT-DST    VARIABLE VT-CAP

\ Extract expression inside {{ ... }}
: VT-EXTRACT-EXPR ( tpl tl -- ea el ok )
  S" {{" SEARCH 0= IF 2DROP 0 0 FALSE EXIT THEN
  2 STR-ADV
  2DUP S" }}" SEARCH 0= IF 2DROP 2DROP 0 0 FALSE EXIT THEN
  DROP NIP OVER - STR-TRIM TRUE ;

VARIABLE VT-ADD-MILLI
: VT-PARSE-TRAIL-OP ( fa fl -- )
  \ Check for "+ N" or "- N" after filter name
  2DUP S" +" SEARCH IF
    1 STR-ADV STR-TRIM SYS-F64-PARSE IF VT-ADD-MILLI +! ELSE DROP THEN
    2DROP EXIT
  ELSE 2DROP THEN
  S" -" SEARCH IF
    1 STR-ADV STR-TRIM SYS-F64-PARSE IF NEGATE VT-ADD-MILLI +! ELSE DROP THEN
  ELSE 2DROP THEN ;

\ Parse filter segment (after '|')
: VT-APPLY-FILTER-SPEC ( fa fl -- )
  STR-TRIM
  2DUP S" float" PREFIX? IF
    1 VT-FLT-MODE !
    2DUP 5 STR-ADV VT-PARSE-TRAIL-OP
    S" (" SEARCH IF
      1 STR-ADV
      2DUP [CHAR] ) STR-FIND-CH DUP 0>= IF
        NIP STR-TRIM VT-DEF-L ! VT-DEF-A ! TRUE VT-HAS-DEF !
      ELSE DROP 2DROP THEN
    ELSE 2DROP THEN EXIT
  THEN
  2DUP S" int" PREFIX? IF
    2 VT-FLT-MODE !
    2DUP 3 STR-ADV VT-PARSE-TRAIL-OP
    S" (" SEARCH IF
      1 STR-ADV
      2DUP [CHAR] ) STR-FIND-CH DUP 0>= IF
        NIP STR-TRIM VT-DEF-L ! VT-DEF-A ! TRUE VT-HAS-DEF !
      ELSE DROP 2DROP THEN
    ELSE 2DROP THEN EXIT
  THEN
  2DUP S" round" PREFIX? IF
    3 VT-FLT-MODE !  0 VT-ROUND-N !
    S" (" SEARCH IF
      1 STR-ADV
      2DUP [CHAR] ) STR-FIND-CH DUP 0>= IF
        NIP STR-TRIM PARSE-NUM IF VT-ROUND-N ! ELSE DROP THEN
      ELSE DROP 2DROP THEN
    ELSE 2DROP THEN EXIT
  THEN
  2DUP S" default" PREFIX? IF
    S" (" SEARCH IF
      1 STR-ADV
      2DUP [CHAR] ) STR-FIND-CH DUP 0>= IF
        NIP STR-TRIM
        \ Strip surrounding single or double quotes
        DUP 2 >= IF
          OVER C@ DUP [CHAR] ' = SWAP CH-QT = OR IF 1 STR-ADV 1- THEN
        THEN
        VT-DEF-L ! VT-DEF-A ! TRUE VT-HAS-DEF !
      ELSE DROP 2DROP THEN
    ELSE 2DROP THEN EXIT
  THEN
  2DUP S" lower" STR= IF 2DROP 1 VT-CASE-MODE ! EXIT THEN
  2DUP S" upper" STR= IF 2DROP 2 VT-CASE-MODE ! EXIT THEN
  2DROP ;

\ Convert bracket notation value_json['a']['b'] or value_json.a.b to dot path in VT-PATH-BUF
VARIABLE VP-S  VARIABLE VP-L  VARIABLE VP-I  VARIABLE VP-O
: VT-NORM-PATH ( expr el -- pa pl )
  VP-L ! VP-S !  0 VP-O !  0 VP-I !
  \ Skip leading "value_json"
  VP-S @ VP-L @ S" value_json" PREFIX? IF 10 VP-I ! THEN
  BEGIN VP-I @ VP-L @ < WHILE
    VP-S @ VP-I @ + C@
    DUP [CHAR] . = IF
      DROP VP-O @ 0> IF [CHAR] . VT-PATH-BUF VP-O @ + C! 1 VP-O +! THEN
      1 VP-I +!
    ELSE DUP [CHAR] [ = IF
      DROP VP-O @ 0> IF [CHAR] . VT-PATH-BUF VP-O @ + C! 1 VP-O +! THEN
      1 VP-I +!
      \ Skip optional quote
      VP-I @ VP-L @ < IF
        VP-S @ VP-I @ + C@ DUP [CHAR] ' = SWAP CH-QT = OR IF 1 VP-I +! THEN
      THEN
      BEGIN VP-I @ VP-L @ < WHILE
        VP-S @ VP-I @ + C@
        DUP [CHAR] ' = OVER CH-QT = OR OVER [CHAR] ] = OR IF
          DROP 1 VP-I +!
          VP-I @ VP-L @ < IF
            VP-S @ VP-I @ + C@ [CHAR] ] = IF 1 VP-I +! THEN
          THEN
          \ break inner
          VP-L @ VP-I @ MAX DROP
          \ use LEAVE-like exit via sentinel? Use flag cleanly below:
          EXIT
        THEN
        VT-PATH-BUF VP-O @ + C! 1 VP-O +!
        1 VP-I +!
      REPEAT
    ELSE DUP IS-WS? IF
      DROP 1 VP-I +!
    ELSE
      VT-PATH-BUF VP-O @ + C! 1 VP-O +!
      1 VP-I +!
    THEN THEN THEN
  REPEAT
  VT-PATH-BUF VP-O @ ;

\ Cleaner bracket-aware path normalizer without early EXIT bug:
VARIABLE VPN-BRK
: VT-BUILD-PATH ( expr el -- pa pl )
  VP-L ! VP-S !  0 VP-O !  0 VP-I !
  VP-S @ VP-L @ S" value_json" PREFIX? IF 10 VP-I ! THEN
  BEGIN VP-I @ VP-L @ < WHILE
    VP-S @ VP-I @ + C@
    DUP [CHAR] . = IF
      DROP VP-O @ 0> IF [CHAR] . VT-PATH-BUF VP-O @ + C! 1 VP-O +! THEN
      1 VP-I +!
    ELSE DUP [CHAR] [ = IF
      DROP VP-O @ 0> IF [CHAR] . VT-PATH-BUF VP-O @ + C! 1 VP-O +! THEN
      1 VP-I +!
      FALSE VPN-BRK !
      BEGIN VP-I @ VP-L @ < VPN-BRK @ 0= AND WHILE
        VP-S @ VP-I @ + C@
        DUP [CHAR] ] = IF DROP TRUE VPN-BRK ! 1 VP-I +!
        ELSE DUP [CHAR] ' = OVER CH-QT = OR IF DROP 1 VP-I +!
        ELSE VT-PATH-BUF VP-O @ + C! 1 VP-O +! 1 VP-I +!
        THEN THEN
      REPEAT
    ELSE DUP IS-WS? IF
      DROP 1 VP-I +!
    ELSE
      VT-PATH-BUF VP-O @ + C! 1 VP-O +!
      1 VP-I +!
    THEN THEN THEN
  REPEAT
  VT-PATH-BUF VP-O @ ;

\ Evaluate a single value expression (quoted literal, value, value_json['key'], value_json.a.b)
\ Returns ( vlen found? ) writing result into VT-VAL-BUF
VARIABLE VE-A  VARIABLE VE-L  VARIABLE VE-KA  VARIABLE VE-KL
: VT-EVAL-ATOM ( expr el -- found? )
  STR-TRIM VE-L ! VE-A !
  0 VT-VLEN !
  VE-L @ 0<= IF FALSE EXIT THEN
  \ Quoted string literal ('...' or "...")
  VE-L @ 2 >= VE-A @ C@ DUP [CHAR] ' = SWAP CH-QT = OR AND IF
    VE-A @ 1+ VE-L @ 2 - 255 MIN DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE
    TRUE EXIT
  THEN
  \ Bare boolean / None / numeric literal
  VE-A @ VE-L @ S" true" STR-CI= IF S" True" DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE TRUE EXIT THEN
  VE-A @ VE-L @ S" false" STR-CI= IF S" False" DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE TRUE EXIT THEN
  VE-A @ VE-L @ S" None" STR= IF S" None" DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE TRUE EXIT THEN
  \ Exact "value"
  VE-A @ VE-L @ S" value" STR= IF
    VT-PAY-A @ VT-PAY-L @ 255 MIN DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE
    TRUE EXIT
  THEN
  \ value.split('<sep>')[<idx>]
  VE-A @ VE-L @ S" value.split(" PREFIX? IF
    VE-A @ VE-L @ 12 STR-ADV ( after '(' )
    DUP 4 >= IF
      OVER 1+ C@ VS-SEP !  \ delimiter byte inside quotes e.g. ','
      2DUP [CHAR] [ STR-FIND-CH DUP 0> IF
        1+ STR-ADV
        2DUP [CHAR] ] STR-FIND-CH DUP 0>= IF NIP ELSE DROP THEN
        PARSE-NUM IF
          ( idx )
          VT-PAY-A @ VT-PAY-L @
          ROT 0 ?DO
            2DUP VS-SEP @ STR-FIND-CH DUP 0< IF
              DROP 2DROP FALSE UNLOOP EXIT
            THEN
            1+ STR-ADV
          LOOP
          2DUP VS-SEP @ STR-FIND-CH DUP 0>= IF NIP ELSE DROP THEN
          255 MIN DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE TRUE EXIT
        ELSE DROP FALSE EXIT THEN
      ELSE DROP 2DROP FALSE EXIT THEN
    ELSE 2DROP FALSE EXIT THEN
  THEN
  \ Direct single bracket key: value_json['...'] or value_json["..."] (allows dots in key like pm2.5!)
  VE-A @ VE-L @ S" value_json[" PREFIX? VE-A @ VE-L @ 1- + C@ [CHAR] ] = AND IF
    VE-A @ VE-L @ 11 STR-ADV 1-
    DUP 2 >= IF OVER C@ DUP [CHAR] ' = SWAP CH-QT = OR IF 1 STR-ADV 1- THEN THEN
    VT-PAY-A @ VT-PAY-L @ 2SWAP J-GET
    DUP JK-STR = IF DROP VT-VAL-BUF 255 J-UNESC VT-VLEN ! TRUE EXIT THEN
    DUP JK-NUM = OVER JK-BOOL = OR IF DROP 255 MIN DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE TRUE EXIT THEN
    DROP 2DROP FALSE EXIT
  THEN
  \ General dot/bracket path: value_json...
  VE-A @ VE-L @ S" value_json" PREFIX? IF
    VE-A @ VE-L @ VT-BUILD-PATH
    VT-PAY-A @ VT-PAY-L @ 2SWAP J-GET-PATH
    DUP JK-STR = IF DROP VT-VAL-BUF 255 J-UNESC VT-VLEN ! TRUE EXIT THEN
    DUP JK-NUM = OVER JK-BOOL = OR IF DROP 255 MIN DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE TRUE EXIT THEN
    DROP 2DROP FALSE EXIT
  THEN
  FALSE ;

\ Evaluate inline ternary condition: "<lhs> is defined", "<lhs> is not defined", "<lhs> == <rhs>", "<lhs> != <rhs>"
VARIABLE VC-LA  VARIABLE VC-LL  VARIABLE VC-RA  VARIABLE VC-RL
256 BUFFER: VC-LBUF  VARIABLE VC-LLEN
: VT-EVAL-COND ( cond cl -- flag )
  STR-TRIM
  2DUP S"  is not defined" SEARCH IF
    DROP NIP OVER - VT-EVAL-ATOM 0= EXIT
  ELSE 2DROP THEN
  2DUP S"  is defined" SEARCH IF
    DROP NIP OVER - VT-EVAL-ATOM EXIT
  ELSE 2DROP THEN
  2DUP S" ==" SEARCH IF
    >R >R OVER R> OVER - STR-TRIM VC-LL ! VC-LA !
    R> 2 - SWAP DROP ( wait: compute rhs cleanly )
    2DROP FALSE EXIT
  ELSE 2DROP THEN
  2DROP FALSE ;

\ Clean ternary condition evaluator using explicit variables
VARIABLE TC-A  VARIABLE TC-L  VARIABLE TC-PA  VARIABLE TC-PL
256 BUFFER: TC-V1  VARIABLE TC-V1L
: VT-COND-OK? ( cond cl -- flag )
  STR-TRIM TC-L ! TC-A !
  TC-A @ TC-L @ S"  is not defined" SEARCH IF
    DROP TC-A @ - TC-A @ SWAP VT-EVAL-ATOM 0= EXIT
  ELSE 2DROP THEN
  TC-A @ TC-L @ S"  is defined" SEARCH IF
    DROP TC-A @ - TC-A @ SWAP VT-EVAL-ATOM EXIT
  ELSE 2DROP THEN
  TC-A @ TC-L @ S" ==" SEARCH IF
    TC-PL ! TC-PA !
    TC-A @  TC-PA @ TC-A @ -  VT-EVAL-ATOM 0= IF FALSE EXIT THEN
    VT-VAL-BUF VT-VLEN @ 255 MIN DUP TC-V1L ! TC-V1 SWAP CMOVE
    TC-PA @ 2 +  TC-PL @ 2 -  VT-EVAL-ATOM 0= IF FALSE EXIT THEN
    TC-V1 TC-V1L @ VT-VAL-BUF VT-VLEN @ STR-CI= EXIT
  ELSE 2DROP THEN
  TC-A @ TC-L @ S" !=" SEARCH IF
    TC-PL ! TC-PA !
    TC-A @  TC-PA @ TC-A @ -  VT-EVAL-ATOM 0= IF TRUE EXIT THEN
    VT-VAL-BUF VT-VLEN @ 255 MIN DUP TC-V1L ! TC-V1 SWAP CMOVE
    TC-PA @ 2 +  TC-PL @ 2 -  VT-EVAL-ATOM 0= IF TRUE EXIT THEN
    TC-V1 TC-V1L @ VT-VAL-BUF VT-VLEN @ STR-CI= 0= EXIT
  ELSE 2DROP THEN
  TC-A @ TC-L @ VT-EVAL-ATOM ;

VARIABLE VT-REM-A  VARIABLE VT-REM-L  VARIABLE VT-HEAD-A  VARIABLE VT-HEAD-L
VARIABLE VT-IFA    VARIABLE VT-IFL    VARIABLE VT-ELA    VARIABLE VT-ELL
: EVAL-VAL-TPL ( tpl tl payload pl dst cap -- dlen ok )
  VT-CAP ! VT-DST ! VT-PAY-L ! VT-PAY-A !
  DUP 0<= IF
    2DROP VT-PAY-A @ VT-PAY-L @ VT-CAP @ MIN DUP >R VT-DST @ SWAP CMOVE R> TRUE EXIT
  THEN
  VT-EXTRACT-EXPR 0= IF
    2DROP VT-PAY-A @ VT-PAY-L @ VT-CAP @ MIN DUP >R VT-DST @ SWAP CMOVE R> TRUE EXIT
  THEN
  \ Check inline ternary: "<then> if <cond> else <else>"
  2DUP S"  if " SEARCH IF
    VT-IFL ! VT-IFA !
    VT-IFA @ VT-IFL @ S"  else " SEARCH IF
      VT-ELL ! VT-ELA !
      \ cond = [VT-IFA+4 .. VT-ELA)
      VT-IFA @ 4 +  VT-ELA @ VT-IFA @ 4 + -  VT-COND-OK? IF
        \ evaluate then = [expr .. VT-IFA)
        DROP VT-IFA @ OVER - VT-EVAL-ATOM
      ELSE
        \ evaluate else = [VT-ELA+6 .. end)
        2DROP VT-ELA @ 6 +  VT-ELL @ 6 -  VT-EVAL-ATOM
      THEN
      IF
        VT-VLEN @ VT-CAP @ MIN DUP >R VT-VAL-BUF VT-DST @ R@ CMOVE R> TRUE EXIT
      ELSE 0 FALSE EXIT THEN
    ELSE 2DROP THEN
  ELSE 2DROP THEN

  0 VT-FLT-MODE !  0 VT-CASE-MODE !  FALSE VT-HAS-DEF !  0 VT-ADD-MILLI !
  \ Split on '|' filters
  2DUP [CHAR] | STR-FIND-CH DUP 0< IF
    DROP STR-TRIM VT-HEAD-L ! VT-HEAD-A !  0 VT-REM-L !
  ELSE
    >R OVER R@ STR-TRIM VT-HEAD-L ! VT-HEAD-A !
    R> 1+ STR-ADV VT-REM-L ! VT-REM-A !
    BEGIN VT-REM-L @ 0> WHILE
      VT-REM-A @ VT-REM-L @ [CHAR] | STR-FIND-CH DUP 0< IF
        DROP VT-REM-A @ VT-REM-L @ VT-APPLY-FILTER-SPEC 0 VT-REM-L !
      ELSE
        >R VT-REM-A @ R@ VT-APPLY-FILTER-SPEC
        R@ 1+ DUP VT-REM-A +! NEGATE VT-REM-L +! R> DROP
      THEN
    REPEAT
  THEN
  \ Evaluate base expression via VT-EVAL-ATOM
  VT-HEAD-A @ VT-HEAD-L @ VT-EVAL-ATOM VT-FOUND !
  VT-FOUND @ 0= IF
    VT-HAS-DEF @ IF
      VT-DEF-A @ VT-DEF-L @ 255 MIN DUP VT-VLEN ! VT-VAL-BUF SWAP CMOVE
    ELSE
      0 FALSE EXIT
    THEN
  THEN
  \ Apply numeric filter if requested
  VT-FLT-MODE @ 1 = IF  \ float
    VT-VAL-BUF VT-VLEN @ SYS-F64-PARSE IF
      VT-ADD-MILLI @ +
      TRUE VT-DST @ VT-CAP @ SYS-F64-FMT TRUE EXIT
    ELSE DROP
      VT-HAS-DEF @ IF
        VT-DEF-A @ VT-DEF-L @ VT-CAP @ MIN DUP >R VT-DST @ SWAP CMOVE R> TRUE EXIT
      THEN
      0 FALSE EXIT
    THEN
  THEN
  VT-FLT-MODE @ 2 = IF  \ int
    VT-VAL-BUF VT-VLEN @ SYS-F64-PARSE IF
      1000 / VT-ADD-MILLI @ 1000 / + SB-TMP4 SB-RESET SB-TMP4 SB-INT
      SB-TMP4 SB-STR VT-CAP @ MIN DUP >R VT-DST @ SWAP CMOVE R> TRUE EXIT
    ELSE DROP
      VT-HAS-DEF @ IF
        VT-DEF-A @ VT-DEF-L @ VT-CAP @ MIN DUP >R VT-DST @ SWAP CMOVE R> TRUE EXIT
      THEN
      0 FALSE EXIT
    THEN
  THEN
  VT-FLT-MODE @ 3 = IF  \ round(n)
    VT-VAL-BUF VT-VLEN @ SYS-F64-PARSE IF
      VT-ROUND-N @ 0= IF
        DUP 0>= IF 500 + ELSE 500 - THEN 1000 /
        SB-TMP4 SB-RESET SB-TMP4 SB-INT
        SB-TMP4 SB-STR VT-CAP @ MIN DUP >R VT-DST @ SWAP CMOVE R> TRUE EXIT
      THEN
      FALSE VT-DST @ VT-CAP @ SYS-F64-FMT TRUE EXIT
    ELSE DROP 0 FALSE EXIT THEN
  THEN
  \ Copy result (applying optional lower/upper)
  VT-VLEN @ VT-CAP @ MIN DUP >R
  0 ?DO
    VT-VAL-BUF I + C@
    VT-CASE-MODE @ 1 = IF TO-LOWER THEN
    VT-DST @ I + C!
  LOOP
  R> TRUE ;

\ ---- Discovery Payload Helpers ----
256 BUFFER: DISC-TILDE
VARIABLE DISC-TILDE-L
256 BUFFER: DISC-TMP
256 BUFFER: DISC-TMP2
VARIABLE D-JA   VARIABLE D-JL

\ Lookup full key or abbreviation key as string
VARIABLE DGS-DST  VARIABLE DGS-CAP  VARIABLE DGS-AA  VARIABLE DGS-AL
: D-STR ( full fl abbr al dst cap -- len found )
  DGS-CAP ! DGS-DST ! DGS-AL ! DGS-AA !
  D-JA @ D-JL @ 2SWAP DGS-DST @ DGS-CAP @ J-GET-STR IF TRUE EXIT THEN
  DROP
  DGS-AL @ 0> IF
    D-JA @ D-JL @ DGS-AA @ DGS-AL @ DGS-DST @ DGS-CAP @ J-GET-STR EXIT
  THEN
  0 FALSE ;

\ Lookup topic field and expand leading or trailing '~' using DISC-TILDE
VARIABLE DT-DST  VARIABLE DT-CAP
: D-TOPIC ( full fl abbr al dst cap -- len found )
  DT-CAP ! DT-DST !
  DISC-TMP 256 D-STR 0= IF DROP 0 FALSE EXIT THEN
  DUP 0<= IF DROP 0 FALSE EXIT THEN
  SB-TMP4 SB-RESET
  \ Leading '~'
  DISC-TMP C@ [CHAR] ~ = IF
    DISC-TILDE DISC-TILDE-L @ SB-TMP4 SB-S
    DISC-TMP 1+ SWAP 1- SB-TMP4 SB-S
  ELSE
    \ Trailing '~'
    DUP 0> IF DISC-TMP OVER 1- + C@ [CHAR] ~ = ELSE FALSE THEN IF
      DISC-TMP SWAP 1- SB-TMP4 SB-S
      DISC-TILDE DISC-TILDE-L @ SB-TMP4 SB-S
    ELSE
      DISC-TMP SWAP SB-TMP4 SB-S
    THEN
  THEN
  SB-TMP4 SB-STR DT-CAP @ MIN DUP >R DT-DST @ SWAP CMOVE R> TRUE ;

\ Append a JSON key/value pair into SB-TMP2 (building base_attrs) if present
VARIABLE DA-CNT
: DA-COMMA ( -- )
  DA-CNT @ 0> IF [CHAR] , SB-TMP2 SB-C THEN
  1 DA-CNT +! ;

: DA-ADD-STR ( k ku v vu -- )
  DA-COMMA SB-TMP2 SB-KV-STR ;

: DA-ADD-RAW ( k ku v vu -- )
  DA-COMMA SB-TMP2 SB-KV-RAW ;

: DA-ADD-BOOL ( k ku flag -- )
  DA-COMMA SB-TMP2 SB-KV-BOOL ;

\ Parse discovery topic: homeassistant/<comp>/[<node>/]<obj>/config
VARIABLE DT-COMP-A  VARIABLE DT-COMP-L
VARIABLE DT-OBJ-A   VARIABLE DT-OBJ-L
VARIABLE DT-P       VARIABLE DT-L

: VALID-DISC-SEG? ( a u -- flag )
  DUP 0<= IF 2DROP FALSE EXIT THEN
  0 ?DO
    DUP I + C@
    DUP IS-ALNUM? OVER [CHAR] _ = OR SWAP [CHAR] - = OR 0= IF
      DROP FALSE UNLOOP EXIT
    THEN
  LOOP DROP TRUE ;

: PARSE-DISC-TOPIC ( topic tl -- ok )
  2DUP S" homeassistant/" PREFIX? 0= IF 2DROP FALSE EXIT THEN
  2DUP S" /config" SUFFIX? 0= IF 2DROP FALSE EXIT THEN
  \ Strip "homeassistant/" (14) and "/config" (7)
  14 STR-ADV 7 -
  DUP 0<= IF 2DROP FALSE EXIT THEN
  \ First '/' separates component from rest
  2DUP [CHAR] / STR-FIND-CH DUP 0<= IF DROP 2DROP FALSE EXIT THEN
  >R OVER R@ DT-COMP-L ! DT-COMP-A !
  R> 1+ STR-ADV
  \ Rest is <obj> or <node>/<obj>
  2DUP [CHAR] / STR-FIND-CH DUP 0>= IF
    >R OVER R@ VALID-DISC-SEG? 0= IF R> DROP 2DROP FALSE EXIT THEN
    R> 1+ STR-ADV
    2DUP [CHAR] / STR-FIND-CH 0>= IF 2DROP FALSE EXIT THEN
  ELSE DROP THEN
  2DUP VALID-DISC-SEG? 0= IF 2DROP FALSE EXIT THEN
  DT-OBJ-L ! DT-OBJ-A !
  TRUE ;

\ ---- Handle Discovery Config Message ----
VARIABLE DH-TA   VARIABLE DH-TL
VARIABLE DH-DOM  VARIABLE DH-IDX  VARIABLE DH-FLG
128 BUFFER: DH-NAME-BUF   VARIABLE DH-NAME-L
128 BUFFER: DH-DEVN-BUF   VARIABLE DH-DEVN-L
128 BUFFER: DH-EID-BUF    VARIABLE DH-EID-L
128 BUFFER: DH-UID-BUF    VARIABLE DH-UID-L
128 BUFFER: DH-STOP-BUF   VARIABLE DH-STOP-L
128 BUFFER: DH-CTOP-BUF   VARIABLE DH-CTOP-L
128 BUFFER: DH-ATOP-BUF   VARIABLE DH-ATOP-L
128 BUFFER: DH-JTOP-BUF   VARIABLE DH-JTOP-L
192 BUFFER: DH-VTPL-BUF   VARIABLE DH-VTPL-L

: DISC-SUBSCRIBE-IF ( a u -- )
  DUP 0> IF MQTT-SUBSCRIBE ELSE 2DROP THEN ;

: DISC-HANDLE-CONFIG ( topic tl payload pl -- )
  D-JL ! D-JA ! DH-TL ! DH-TA !
  DH-TA @ DH-TL @ PARSE-DISC-TOPIC 0= IF EXIT THEN
  DT-COMP-A @ DT-COMP-L @ PARSE-DOM DUP 0= IF DROP EXIT THEN DH-DOM !

  \ Empty payload -> remove discovered entity!
  D-JL @ 0= IF
    DH-TA @ DH-TL @ MD-FIND-DTOP DUP 0>= IF
      DUP MD-EID 0 0 ENT-REMOVE DROP
      FALSE SWAP MD-USED!
    ELSE DROP THEN
    EXIT
  THEN

  \ Reject invalid / truncated JSON discovery payloads
  D-JA @ D-JL @ J-KIND JK-OBJ <> IF EXIT THEN
  D-JA @ D-JL @ J-SKIP-VAL NIP NIP 0= IF EXIT THEN

  \ Extract '~' base topic if present
  D-JA @ D-JL @ S" ~" DISC-TILDE 256 J-GET-STR IF DISC-TILDE-L ! ELSE DROP 0 DISC-TILDE-L ! THEN

  \ Extract unique_id
  S" unique_id" S" uniq_id" DH-UID-BUF 128 D-STR IF DH-UID-L ! ELSE DROP 0 DH-UID-L ! THEN

  \ Find existing descriptor by unique_id or discovery topic, or allocate new
  FALSE >R  \ is_new_desc?
  DH-UID-BUF DH-UID-L @ MD-FIND-UID DUP 0< IF
    DROP DH-TA @ DH-TL @ MD-FIND-DTOP DUP 0< IF
      DROP MD-ALLOC DUP 0< IF DROP R> DROP EXIT THEN
      R> DROP TRUE >R
    THEN
  THEN
  DH-IDX !

  \ Reject binary_sensor/sensor without state_topic; reject switch/button/number/select without command_topic
  S" state_topic" S" stat_t" DH-STOP-BUF 128 D-TOPIC IF DH-STOP-L ! ELSE DROP 0 DH-STOP-L ! THEN
  S" command_topic" S" cmd_t" DH-CTOP-BUF 128 D-TOPIC IF DH-CTOP-L ! ELSE DROP 0 DH-CTOP-L ! THEN
  DH-DOM @ DOM-CLIMATE = IF
    DH-STOP-L @ 0= IF S" mode_state_topic" S" mode_stat_t" DH-STOP-BUF 128 D-TOPIC IF DH-STOP-L ! ELSE DROP THEN THEN
    DH-CTOP-L @ 0= IF S" mode_command_topic" S" mode_cmd_t" DH-CTOP-BUF 128 D-TOPIC IF DH-CTOP-L ! ELSE DROP THEN THEN
  THEN
  DH-STOP-L @ 0= DH-DOM @ DOM-BINSENS = AND
  DH-CTOP-L @ 0= DH-DOM @ DOM-SWITCH = DH-DOM @ DOM-BUTTON = OR DH-DOM @ DOM-NUMBER = OR DH-DOM @ DOM-SELECT = OR AND OR IF
    R> IF FALSE DH-IDX @ MD-USED! THEN EXIT
  THEN

  DH-DOM @ DH-IDX @ MD-DOM!
  DH-TA @ DH-TL @ DH-IDX @ MD-DTOP!
  DH-UID-BUF DH-UID-L @ DH-IDX @ MD-UID!
  DH-UID-L @ 0> IF REG-MARK-DIRTY THEN

  \ Extract device.name if present
  0 DH-DEVN-L !
  D-JA @ D-JL @ S" device" J-GET JK-OBJ = IF
    S" name" DH-DEVN-BUF 128 J-GET-STR IF DH-DEVN-L ! ELSE DROP THEN
  ELSE 2DROP THEN
  DH-DEVN-L @ 0= IF
    D-JA @ D-JL @ S" dev" J-GET JK-OBJ = IF
      S" name" DH-DEVN-BUF 128 J-GET-STR IF DH-DEVN-L ! ELSE DROP THEN
    ELSE 2DROP THEN
  THEN

  \ Extract entity name (for unnamed button, HA defaults to capitalized device_class or "MQTT Button")
  S" name" S" " DH-NAME-BUF 128 D-STR IF DH-NAME-L ! ELSE DROP 0 DH-NAME-L ! THEN
  DH-NAME-L @ 0= DH-DEVN-L @ 0= AND DH-DOM @ DOM-BUTTON = AND IF
    S" device_class" S" dev_cla" DISC-TMP 64 D-STR IF
      127 MIN DUP DH-NAME-L ! DISC-TMP DH-NAME-BUF ROT CMOVE
      DH-NAME-L @ 0> IF DH-NAME-BUF C@ DUP [CHAR] a >= OVER [CHAR] z <= AND IF 32 - THEN DH-NAME-BUF C! THEN
    ELSE DROP
      S" MQTT Button" DUP DH-NAME-L ! DH-NAME-BUF SWAP CMOVE
    THEN
  THEN

  \ Determine entity_id (preserve existing entity_id on rediscovery of same unique_id!)
  R@ 0= DH-IDX @ MD-EID NIP 0> AND IF
    DH-IDX @ MD-EID 127 MIN DUP DH-EID-L ! DH-EID-BUF SWAP CMOVE
  ELSE
    SB-TMP1 SB-RESET
    S" default_entity_id" S" def_ent_id" DISC-TMP 128 D-STR IF
      DISC-TMP OVER [CHAR] . STR-FIND-CH 0>= IF
        DISC-TMP SWAP SB-TMP1 SB-S
      ELSE
        DH-DOM @ DOM-NAME SB-TMP1 SB-S [CHAR] . SB-TMP1 SB-C
        DISC-TMP SWAP SB-TMP1 SB-SLUG
      THEN
    ELSE DROP
      DH-DOM @ DOM-NAME SB-TMP1 SB-S [CHAR] . SB-TMP1 SB-C
      S" object_id" S" obj_id" DISC-TMP 128 D-STR IF
        DISC-TMP SWAP SB-TMP1 SB-SLUG
      ELSE DROP
        DH-NAME-L @ 0> IF
          DH-DEVN-L @ 0> IF
            D-JA @ D-JL @ S" has_entity_name" J-GET-BOOL IF
              IF
                DH-DEVN-BUF DH-DEVN-L @ SB-TMP1 SB-SLUG
                [CHAR] _ SB-TMP1 SB-C
              THEN
            ELSE DROP THEN
          THEN
          DH-NAME-BUF DH-NAME-L @ SB-TMP1 SB-SLUG
        ELSE DH-DEVN-L @ 0> IF
          DH-DEVN-BUF DH-DEVN-L @ SB-TMP1 SB-SLUG
        ELSE
          DT-OBJ-A @ DT-OBJ-L @ SB-TMP1 SB-SLUG
        THEN THEN
      THEN
    THEN
    \ Deduplicate entity_id if another live MQTT descriptor already owns this slug
    SB-TMP1 SB-STR MD-FIND-EID DUP 0>= SWAP DH-IDX @ <> AND IF
      SB-TMP1 SB-STR 120 MIN DUP DD-BLEN ! DISC-TMP2 SWAP CMOVE
      2 DD-N !
      BEGIN
        SB-TMP1 SB-RESET
        DISC-TMP2 DD-BLEN @ SB-TMP1 SB-S [CHAR] _ SB-TMP1 SB-C DD-N @ SB-TMP1 SB-INT
        SB-TMP1 SB-STR MD-FIND-EID 0>= WHILE
        1 DD-N +!
      REPEAT
    THEN
    SB-TMP1 SB-STR 127 MIN DUP DH-EID-L ! DH-EID-BUF SWAP CMOVE
    DH-EID-BUF DH-EID-L @ DH-IDX @ MD-EID!
  THEN

  \ Extract remaining topics
  DH-DOM @ DOM-CLIMATE <> IF
    S" command_topic" S" cmd_t" DH-CTOP-BUF 128 D-TOPIC IF DH-CTOP-L ! ELSE DROP 0 DH-CTOP-L ! THEN
  THEN
  S" availability_topic" S" avty_t" DH-ATOP-BUF 128 D-TOPIC IF DH-ATOP-L ! ELSE DROP 0 DH-ATOP-L ! THEN
  DH-ATOP-L @ 0= IF
    D-JA @ D-JL @ S" availability" J-GET JK-ARR = IF
      0 J-ARRAY-NTH JK-OBJ = IF
        S" topic" DH-ATOP-BUF 128 J-GET-STR IF DH-ATOP-L ! ELSE DROP THEN
      ELSE 2DROP THEN
    ELSE 2DROP THEN
  THEN
  S" json_attributes_topic" S" json_attr_t" DH-JTOP-BUF 128 D-TOPIC IF DH-JTOP-L ! ELSE DROP 0 DH-JTOP-L ! THEN
  S" value_template" S" val_tpl" DH-VTPL-BUF 192 D-STR IF DH-VTPL-L ! ELSE DROP 0 DH-VTPL-L ! THEN
  DH-VTPL-L @ 0= DH-DOM @ DOM-LIGHT = AND IF
    S" state_template" S" stat_tpl" DH-VTPL-BUF 192 D-STR IF DH-VTPL-L ! ELSE DROP THEN
  THEN

  DH-STOP-BUF DH-STOP-L @ DH-IDX @ MD-STOP!
  DH-CTOP-BUF DH-CTOP-L @ DH-IDX @ MD-CTOP!
  DH-ATOP-BUF DH-ATOP-L @ DH-IDX @ MD-ATOP!
  DH-JTOP-BUF DH-JTOP-L @ DH-IDX @ MD-JTOP!
  DH-VTPL-BUF DH-VTPL-L @ DH-IDX @ MD-VTPL!

  \ Light brightness / climate current_temperature topics
  S" brightness_command_topic" S" bri_cmd_t" DISC-TMP 96 D-TOPIC IF DISC-TMP SWAP DH-IDX @ MD-BCMD! ELSE DROP THEN
  S" brightness_state_topic" S" bri_stat_t" DISC-TMP 96 D-TOPIC IF DISC-TMP SWAP DH-IDX @ MD-BSTAT! ELSE DROP THEN
  DH-DOM @ DOM-CLIMATE = IF
    S" current_temperature_topic" S" curr_temp_t" DISC-TMP 96 D-TOPIC IF DISC-TMP SWAP DH-IDX @ MD-BSTAT! ELSE DROP THEN
  THEN
  D-JA @ D-JL @ S" brightness_scale" J-GET-INT IF ELSE DROP 255 THEN DH-IDX @ MD-BSCL!

  \ Payloads (with HA defaults)
  S" payload_on" S" pl_on" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP S" ON" THEN DH-IDX @ MD-PON!
  S" payload_off" S" pl_off" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP S" OFF" THEN DH-IDX @ MD-POFF!
  S" state_on" S" stat_on" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP DH-IDX @ MD-PON THEN DH-IDX @ MD-STON!
  S" state_off" S" stat_off" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP DH-IDX @ MD-POFF THEN DH-IDX @ MD-STOFF!
  S" payload_available" S" pl_avail" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP S" online" THEN DH-IDX @ MD-PAV!
  S" payload_not_available" S" pl_not_avail" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP S" offline" THEN DH-IDX @ MD-PNAV!
  S" payload_open" S" pl_open" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP S" OPEN" THEN DH-IDX @ MD-POPEN!
  S" payload_close" S" pl_cls" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP S" CLOSE" THEN DH-IDX @ MD-PCLS!
  S" payload_stop" S" pl_stop" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP S" STOP" THEN DH-IDX @ MD-PSTOP!
  DH-DOM @ DOM-BUTTON = IF
    S" payload_press" S" pl_prs" DISC-TMP 32 D-STR IF DISC-TMP SWAP ELSE DROP S" PRESS" THEN DH-IDX @ MD-PON!
  THEN

  \ Flags: preserve DF-IS-AVAIL across rediscovery if availability_topic unchanged!
  R@ 0= IF DH-IDX @ MD-FLG@ DF-IS-AVAIL AND ELSE 0 THEN DH-FLG !
  D-JA @ D-JL @ S" optimistic" J-GET-BOOL IF
    IF DH-FLG @ DF-OPTIMISTIC OR DH-FLG ! THEN
  ELSE DROP
    DH-STOP-L @ 0= DH-DOM @ DOM-SWITCH = DH-DOM @ DOM-LIGHT = OR DH-DOM @ DOM-NUMBER = OR DH-DOM @ DOM-SELECT = OR DH-DOM @ DOM-FAN = OR DH-DOM @ DOM-COVER = OR AND IF
      DH-FLG @ DF-OPTIMISTIC OR DH-FLG !
    THEN
  THEN
  D-JA @ D-JL @ S" force_update" J-GET-BOOL IF
    IF DH-FLG @ DF-FORCE-UPD OR DH-FLG ! THEN
  ELSE DROP THEN
  DH-ATOP-L @ 0> IF
    DH-FLG @ DF-HAS-AVAIL OR DH-FLG !
  THEN
  S" schema" S" " DISC-TMP 32 D-STR IF
    DISC-TMP OVER S" json" STR= IF DH-FLG @ DF-LIGHT-JSON OR DH-FLG ! THEN
    DISC-TMP SWAP S" template" STR= IF
      DH-FLG @ DF-LIGHT-TPL OR DH-FLG !
      S" on" DH-IDX @ MD-STON!
      S" off" DH-IDX @ MD-STOFF!
    THEN
  ELSE DROP THEN
  D-JA @ D-JL @ S" retain" J-GET-BOOL IF
    IF DH-FLG @ DF-RETAIN-CMD OR DH-FLG ! THEN
  ELSE DROP THEN
  DH-FLG @ DH-IDX @ MD-FLG!
  D-JA @ D-JL @ S" qos" J-GET-INT IF ELSE DROP 0 THEN DH-IDX @ MD-QOS!

  \ Build base_attrs JSON in SB-TMP2
  SB-TMP2 SB-RESET  0 DA-CNT !
  [CHAR] { SB-TMP2 SB-C
  DH-FLG @ DF-OPTIMISTIC AND 0<> IF S" assumed_state" TRUE DA-ADD-BOOL THEN
  S" device_class" S" dev_cla" DISC-TMP 64 D-STR IF
    DUP >R DISC-TMP R@ S" date" STR= IF DH-FLG @ DF-DATE-CLS OR DH-FLG ! THEN
    S" device_class" DISC-TMP R> DA-ADD-STR
  ELSE DROP THEN
  DH-NAME-L @ 0> IF
    S" friendly_name" DH-NAME-BUF DH-NAME-L @ DA-ADD-STR
  ELSE DH-DEVN-L @ 0> IF
    S" friendly_name" DH-DEVN-BUF DH-DEVN-L @ DA-ADD-STR
  THEN THEN
  S" icon" S" ic" DISC-TMP 64 D-STR IF >R S" icon" DISC-TMP R> DA-ADD-STR ELSE DROP THEN
  S" unit_of_measurement" S" unit_of_meas" DISC-TMP 64 D-STR IF
    DH-DOM @ DOM-SENSOR = IF DH-FLG @ DF-NUM-SENSOR OR DH-FLG ! THEN
    >R S" unit_of_measurement" DISC-TMP R> DA-ADD-STR
  ELSE DROP THEN
  S" state_class" S" stat_cla" DISC-TMP 64 D-STR IF
    DH-DOM @ DOM-SENSOR = IF DH-FLG @ DF-NUM-SENSOR OR DH-FLG ! THEN
    >R S" state_class" DISC-TMP R> DA-ADD-STR
  ELSE DROP THEN
  DH-FLG @ DH-IDX @ MD-FLG!
  DH-DOM @ DOM-NUMBER = IF
    D-JA @ D-JL @ S" min" J-GET JK-NUM = IF S" min" 2SWAP DA-ADD-RAW ELSE 2DROP S" min" S" 0.0" DA-ADD-RAW THEN
    D-JA @ D-JL @ S" max" J-GET JK-NUM = IF S" max" 2SWAP DA-ADD-RAW ELSE 2DROP S" max" S" 100.0" DA-ADD-RAW THEN
    D-JA @ D-JL @ S" step" J-GET JK-NUM = IF S" step" 2SWAP DA-ADD-RAW ELSE 2DROP S" step" S" 1.0" DA-ADD-RAW THEN
    S" mode" S" " DISC-TMP 32 D-STR IF >R S" mode" DISC-TMP R> DA-ADD-STR ELSE DROP S" mode" S" auto" DA-ADD-STR THEN
  THEN
  DH-DOM @ DOM-SELECT = IF
    D-JA @ D-JL @ S" options" J-GET JK-ARR = IF S" options" 2SWAP DA-ADD-RAW ELSE 2DROP S" options" S" []" DA-ADD-RAW THEN
  THEN
  DH-DOM @ DOM-FAN = IF
    S" supported_features" S" 48" DA-ADD-RAW
  THEN
  DH-DOM @ DOM-COVER = IF
    S" is_closed" S" null" DA-ADD-RAW
    S" supported_features" S" 11" DA-ADD-RAW
  THEN
  DH-DOM @ DOM-CLIMATE = IF
    S" current_temperature" S" null" DA-ADD-RAW
    DA-COMMA S" hvac_modes" SB-TMP2 SB-JSTR S" :[" SB-TMP2 SB-S
    S" auto" SB-TMP2 SB-JSTR [CHAR] , SB-TMP2 SB-C
    S" off" SB-TMP2 SB-JSTR [CHAR] , SB-TMP2 SB-C
    S" cool" SB-TMP2 SB-JSTR [CHAR] , SB-TMP2 SB-C
    S" heat" SB-TMP2 SB-JSTR [CHAR] , SB-TMP2 SB-C
    S" dry" SB-TMP2 SB-JSTR [CHAR] , SB-TMP2 SB-C
    S" fan_only" SB-TMP2 SB-JSTR [CHAR] ] SB-TMP2 SB-C
    S" max_temp" S" 35" DA-ADD-RAW
    S" min_temp" S" 7" DA-ADD-RAW
    S" supported_features" S" 385" DA-ADD-RAW
    S" target_temp_step" S" 1.0" DA-ADD-RAW
    S" temperature" S" 21.0" DA-ADD-RAW
    S" temperature_unit" S" °C" DA-ADD-STR
  THEN
  DH-DOM @ DOM-LIGHT = IF
    S" color_mode" S" null" DA-ADD-RAW
    DH-IDX @ MD-BCMD NIP 0> DH-FLG @ DF-LIGHT-JSON AND 0<> OR IF
      S" brightness" S" null" DA-ADD-RAW
      DA-COMMA S" supported_color_modes" SB-TMP2 SB-JSTR S" :[" SB-TMP2 SB-S S" brightness" SB-TMP2 SB-JSTR [CHAR] ] SB-TMP2 SB-C
      S" supported_features" S" 40" DA-ADD-RAW
    ELSE DH-FLG @ DF-LIGHT-TPL AND 0<> IF
      DA-COMMA S" supported_color_modes" SB-TMP2 SB-JSTR S" :[" SB-TMP2 SB-S S" onoff" SB-TMP2 SB-JSTR [CHAR] ] SB-TMP2 SB-C
      S" supported_features" S" 40" DA-ADD-RAW
    ELSE
      DA-COMMA S" supported_color_modes" SB-TMP2 SB-JSTR S" :[" SB-TMP2 SB-S S" onoff" SB-TMP2 SB-JSTR [CHAR] ] SB-TMP2 SB-C
      S" supported_features" S" 0" DA-ADD-RAW
    THEN THEN
  THEN
  [CHAR] } SB-TMP2 SB-C
  SB-TMP2 SB-STR DH-IDX @ MD-ATTRS!

  \ Subscribe to state / availability / json_attributes / brightness / current_temperature topics
  DH-STOP-BUF DH-STOP-L @ DISC-SUBSCRIBE-IF
  DH-ATOP-BUF DH-ATOP-L @ DISC-SUBSCRIBE-IF
  DH-JTOP-BUF DH-JTOP-L @ DISC-SUBSCRIBE-IF
  DH-IDX @ MD-BSTAT DISC-SUBSCRIBE-IF

  \ Initial entity state (force emit when brand-new descriptor binds to a restored entity!)
  R> >R
  DH-EID-BUF DH-EID-L @ ENT-FIND 0< IF
    ES-RESET-CTX
    DH-EID-BUF DH-EID-L @ ES-ID-L ! ES-ID-A !
    DH-FLG @ DF-HAS-AVAIL AND 0<> IF S" unavailable" ELSE S" unknown" THEN ES-ST-L ! ES-ST-A !
    SB-TMP2 SB-STR ES-AT-L ! ES-AT-A !
    ENT-COMMIT DROP DROP DROP
    \ HA emits a second state write when a force_update entity with unique_id binds to registry
    DH-FLG @ DF-FORCE-UPD AND 0<> DH-UID-L @ 0> AND IF
      ES-RESET-CTX  TRUE ES-FORCE !
      DH-EID-BUF DH-EID-L @ ES-ID-L ! ES-ID-A !
      DH-FLG @ DF-HAS-AVAIL AND 0<> IF S" unavailable" ELSE S" unknown" THEN ES-ST-L ! ES-ST-A !
      SB-TMP2 SB-STR ES-AT-L ! ES-AT-A !
      ENT-COMMIT DROP DROP DROP
    THEN
  ELSE
    DH-EID-BUF DH-EID-L @ ENT-FIND >R
    R@ ENT-REST@ IF
      FALSE R@ ENT-REST!
      R@ ENT-ST-GET S" unavailable" STR= R@ ENT-ST-GET S" unknown" STR= OR IF
        DH-FLG @ DF-HAS-AVAIL AND 0<> IF
          S" unavailable"
        ELSE DH-DOM @ DOM-SWITCH = DH-FLG @ DF-OPTIMISTIC AND 0<> AND IF
          S" off"
        ELSE
          S" unknown"
        THEN THEN
        DUP >R SCRATCH-C SWAP CMOVE R>
      ELSE
        R@ ENT-ST-GET SCRATCH-C SWAP 255 MIN DUP >R CMOVE R>
      THEN
      FALSE R@ ENT-USED!  \ clear restored slot so fresh boot ts/context is generated
    ELSE
      R@ ENT-ST-GET SCRATCH-C SWAP 255 MIN DUP >R CMOVE R>
    THEN
    R> DROP
    ES-RESET-CTX
    DH-EID-BUF DH-EID-L @ ES-ID-L ! ES-ID-A !
    SCRATCH-C SWAP ES-ST-L ! ES-ST-A !
    SB-TMP2 SB-STR ES-AT-L ! ES-AT-A !
    R@ ES-FORCE !
    ENT-COMMIT DROP DROP DROP
  THEN
  R> DROP ;

\ ---- Handle Inbound MQTT Message (Discovery OR Entity Topic) ----
256 BUFFER: IM-VAL-BUF
VARIABLE IM-TA  VARIABLE IM-TL  VARIABLE IM-PA  VARIABLE IM-PL  VARIABLE IM-RET
VARIABLE IM-IDX VARIABLE IM-EIDX

VARIABLE DUE-MD  VARIABLE DUE-SA  VARIABLE DUE-SL
: DISC-APPLY-STATE ( md-idx st su -- )
  DUE-SL ! DUE-SA ! DUE-MD !
  \ Always cache latest known state so it restores cleanly when entity comes online
  DUE-SL @ 127 MIN DUP DUE-MD @ CELLS MD-PEND-LEN + !
  DUE-SA @ SWAP DUE-MD @ 128 * MD-PEND-ST + SWAP CMOVE
  DUE-MD @ MD-FLG@ DUP DF-HAS-AVAIL AND 0<> SWAP DF-IS-AVAIL AND 0= AND IF
    EXIT  \ currently unavailable; cached for when entity comes online!
  THEN
  ES-RESET-CTX
  DUE-MD @ MD-EID ES-ID-L ! ES-ID-A !
  DUE-SA @ DUE-SL @ ES-ST-L ! ES-ST-A !
  \ If a recent command (<5s) was sent to this entity, inherit its context (matches HA!)
  DUE-MD @ CELLS MD-CMD-CIDL + @ 0>
  SYS-NOW-NS DUE-MD @ CELLS MD-CMD-NS + @ - 5000000000 < AND IF
    DUE-MD @ 32 * MD-CMD-CID +  DUE-MD @ CELLS MD-CMD-CIDL + @  ES-CID-L ! ES-CID-A !
    DUE-MD @ 32 * MD-CMD-PID +  DUE-MD @ CELLS MD-CMD-PIDL + @  ES-PID-L ! ES-PID-A !
    DUE-MD @ 32 * MD-CMD-UID +  DUE-MD @ CELLS MD-CMD-UIDL + @  ES-UID-L ! ES-UID-A !
    0 DUE-MD @ CELLS MD-CMD-CIDL + !
  THEN
  \ Preserve current entity attributes (updating color_mode on light on/off)
  DUE-MD @ MD-EID ENT-FIND DUP 0>= IF
    ENT-ATTR-GET
  ELSE DROP DUE-MD @ MD-ATTRS THEN
  DUE-MD @ MD-DOM@ DOM-LIGHT = IF
    SB-TMP3 SB-RESET
    DUE-SA @ DUE-SL @ S" on" STR= IF
      DUE-MD @ MD-BCMD NIP 0> DUE-MD @ MD-FLG@ DF-LIGHT-JSON AND 0<> OR IF
        S" {" SB-TMP4 SB-RESET SB-TMP4 SB-S S" color_mode" S" brightness" SB-TMP4 SB-KV-STR S" }" SB-TMP4 SB-S
      ELSE
        S" {" SB-TMP4 SB-RESET SB-TMP4 SB-S S" color_mode" S" onoff" SB-TMP4 SB-KV-STR S" }" SB-TMP4 SB-S
      THEN
    ELSE
      S" {" SB-TMP4 SB-RESET SB-TMP4 SB-S S" color_mode" S" null" SB-TMP4 SB-KV-RAW S" }" SB-TMP4 SB-S
    THEN
    SB-TMP4 SB-STR SB-TMP3 J-OBJ-MERGE
    SB-TMP3 SB-STR
  THEN
  ES-AT-L ! ES-AT-A !
  DUE-MD @ MD-FLG@ DF-FORCE-UPD AND 0<> ES-FORCE !
  ENT-COMMIT DROP DROP DROP ;

: DISC-HANDLE-STATE-MSG ( md-idx -- )
  IM-IDX !
  IM-IDX @ MD-DOM@ DOM-LIGHT = IM-IDX @ MD-FLG@ DF-LIGHT-JSON AND 0<> AND IF
    IM-PA @ IM-PL @ S" state" IM-VAL-BUF 64 J-GET-STR IF
      IM-VAL-BUF SWAP
      2DUP S" ON" STR-CI= IF 2DROP S" on" ELSE
      2DUP S" OFF" STR-CI= IF 2DROP S" off" ELSE 2DROP EXIT THEN THEN
      IM-IDX @ -ROT DISC-APPLY-STATE
    ELSE DROP THEN
    EXIT
  THEN
  \ Evaluate value_template if present
  IM-IDX @ MD-VTPL IM-PA @ IM-PL @ IM-VAL-BUF 255 EVAL-VAL-TPL 0= IF
    DROP EXIT
  THEN
  ( vlen )
  IM-IDX @ MD-DOM@
  DUP DOM-SWITCH = OVER DOM-LIGHT = OR OVER DOM-BINSENS = OR OVER DOM-FAN = OR IF
    DROP
    IM-VAL-BUF OVER IM-IDX @ MD-STON STR= IF
      DROP IM-IDX @ S" on" DISC-APPLY-STATE EXIT
    THEN
    IM-VAL-BUF OVER IM-IDX @ MD-STOFF STR= IF
      DROP IM-IDX @ S" off" DISC-APPLY-STATE EXIT
    THEN
    DROP EXIT
  THEN
  DUP DOM-COVER = IF
    DROP
    \ Update is_closed attribute alongside cover state
    >R
    SB-TMP3 SB-RESET
    IM-IDX @ MD-EID ENT-FIND DUP 0>= IF ENT-ATTR-GET ELSE DROP IM-IDX @ MD-ATTRS THEN
    IM-VAL-BUF R@ S" closed" STR= IF
      S" {" SB-TMP4 SB-RESET SB-TMP4 SB-S S" is_closed" TRUE SB-TMP4 SB-KV-BOOL S" }" SB-TMP4 SB-S
    ELSE IM-VAL-BUF R@ S" open" STR= IM-VAL-BUF R@ S" opening" STR= OR IM-VAL-BUF R@ S" closing" STR= OR IF
      S" {" SB-TMP4 SB-RESET SB-TMP4 SB-S S" is_closed" FALSE SB-TMP4 SB-KV-BOOL S" }" SB-TMP4 SB-S
    ELSE
      S" {}" SB-TMP4 SB-RESET SB-TMP4 SB-S
    THEN THEN
    SB-TMP4 SB-STR SB-TMP3 J-OBJ-MERGE
    ES-RESET-CTX
    IM-IDX @ MD-EID ES-ID-L ! ES-ID-A !
    IM-VAL-BUF R> ES-ST-L ! ES-ST-A !
    SB-TMP3 SB-STR ES-AT-L ! ES-AT-A !
    ENT-COMMIT DROP DROP DROP EXIT
  THEN
  DROP
  \ Sensor "None" -> "unknown" (HA convention)
  IM-IDX @ MD-DOM@ DOM-SENSOR = IF
    IM-VAL-BUF OVER S" None" STR= IF
      DROP IM-IDX @ S" unknown" DISC-APPLY-STATE EXIT
    THEN
    \ Date sensor: truncate YYYY-MM-DDT... -> YYYY-MM-DD
    IM-IDX @ MD-FLG@ DF-DATE-CLS AND 0<> IF
      DUP 10 > IF IM-VAL-BUF 10 + C@ [CHAR] T = IF DROP 10 THEN THEN
    THEN
    \ Numeric sensor (unit_of_measurement / state_class): ignore non-numeric values
    IM-IDX @ MD-FLG@ DF-NUM-SENSOR AND 0<> IF
      IM-VAL-BUF OVER SYS-F64-PARSE NIP 0= IF DROP EXIT THEN
    THEN
  THEN
  \ sensor / number / select / climate -> store evaluated string directly
  IM-IDX @ IM-VAL-BUF ROT DISC-APPLY-STATE ;

: DISC-HANDLE-AVAIL-MSG ( md-idx -- )
  IM-IDX !
  IM-PA @ IM-PL @ IM-IDX @ MD-PAV STR= IF
    IM-IDX @ MD-FLG@ DF-IS-AVAIL OR IM-IDX @ MD-FLG!
    IM-IDX @ MD-EID ENT-FIND DUP 0>= IF
      ENT-ST-GET S" unavailable" STR= IF
        IM-IDX @ CELLS MD-PEND-LEN + @ DUP 0> IF
          IM-IDX @ 128 * MD-PEND-ST + SWAP IM-IDX @ -ROT DISC-APPLY-STATE
        ELSE
          DROP IM-IDX @ S" unknown" DISC-APPLY-STATE
        THEN
      THEN
    ELSE DROP THEN
    EXIT
  THEN
  IM-PA @ IM-PL @ IM-IDX @ MD-PNAV STR= IF
    IM-IDX @ MD-FLG@ DF-IS-AVAIL INVERT AND IM-IDX @ MD-FLG!
    ES-RESET-CTX
    IM-IDX @ MD-EID ES-ID-L ! ES-ID-A !
    S" unavailable" ES-ST-L ! ES-ST-A !
    IM-IDX @ MD-EID ENT-FIND DUP 0>= IF ENT-ATTR-GET ELSE DROP IM-IDX @ MD-ATTRS THEN
    ES-AT-L ! ES-AT-A !
    ENT-COMMIT DROP DROP DROP
  THEN ;

: DISC-HANDLE-JATTR-MSG ( md-idx -- )
  IM-IDX !
  IM-PA @ IM-PL @ J-KIND JK-OBJ <> IF EXIT THEN
  IM-IDX @ MD-EID ENT-FIND DUP 0< IF DROP EXIT THEN
  IM-EIDX !
  SB-TMP3 SB-RESET
  IM-IDX @ MD-ATTRS IM-PA @ IM-PL @ SB-TMP3 J-OBJ-MERGE
  ES-RESET-CTX
  IM-IDX @ MD-EID ES-ID-L ! ES-ID-A !
  IM-EIDX @ ENT-ST-GET ES-ST-L ! ES-ST-A !
  SB-TMP3 SB-STR ES-AT-L ! ES-AT-A !
  ENT-COMMIT DROP DROP DROP ;

: DISC-HANDLE-BSTAT-MSG ( md-idx -- )
  IM-IDX !
  IM-IDX @ MD-DOM@ DOM-CLIMATE = IF
    IM-PA @ IM-PL @ SYS-F64-PARSE 0= IF DROP EXIT THEN
    TRUE IM-VAL-BUF 64 SYS-F64-FMT >R
    IM-IDX @ MD-EID ENT-FIND DUP 0< IF DROP R> DROP EXIT THEN
    IM-EIDX !
    SB-TMP4 SB-RESET S" {" SB-TMP4 SB-S
    S" current_temperature" IM-VAL-BUF R> SB-TMP4 SB-KV-RAW
    S" }" SB-TMP4 SB-S
    SB-TMP3 SB-RESET
    IM-EIDX @ ENT-ATTR-GET SB-TMP4 SB-STR SB-TMP3 J-OBJ-MERGE
    ES-RESET-CTX
    IM-IDX @ MD-EID ES-ID-L ! ES-ID-A !
    IM-EIDX @ ENT-ST-GET ES-ST-L ! ES-ST-A !
    SB-TMP3 SB-STR ES-AT-L ! ES-AT-A !
    ENT-COMMIT DROP DROP DROP
  THEN ;

: DISC-ON-MQTT-MSG ( topic tl payload pl retain -- )
  IM-RET ! IM-PL ! IM-PA ! IM-TL ! IM-TA !
  \ Discovery config message?
  IM-TA @ IM-TL @ S" homeassistant/" PREFIX?
  IM-TA @ IM-TL @ S" /config" SUFFIX? AND IF
    IM-TA @ IM-TL @ IM-PA @ IM-PL @ DISC-HANDLE-CONFIG
    EXIT
  THEN
  \ Dispatch to all matching descriptors
  MAX-MDESC 0 DO
    I MD-USED@ IF
      I MD-ATOP DUP 0> IF
        IM-TA @ IM-TL @ STR= IF I DISC-HANDLE-AVAIL-MSG THEN
      ELSE 2DROP THEN
      I MD-STOP DUP 0> IF
        IM-TA @ IM-TL @ STR= IF I DISC-HANDLE-STATE-MSG THEN
      ELSE 2DROP THEN
      I MD-JTOP DUP 0> IF
        IM-TA @ IM-TL @ STR= IF I DISC-HANDLE-JATTR-MSG THEN
      ELSE 2DROP THEN
      I MD-BSTAT DUP 0> IF
        IM-TA @ IM-TL @ STR= IF I DISC-HANDLE-BSTAT-MSG THEN
      ELSE 2DROP THEN
    THEN
  LOOP ;

\ Save unique_id MQTT entity registry (entity_id\tfriendly_name\n)
128 BUFFER: DSR-FN
: DISC-SAVE-REGISTRY ( path u -- ok )
  SB-PERSIST SB-RESET
  MAX-MDESC 0 DO
    I MD-USED@ IF
      I MD-UID NIP 0> IF
        I MD-EID SB-PERSIST SB-S
        CH-TAB SB-PERSIST SB-C
        I MD-ATTRS S" friendly_name" DSR-FN 127 J-GET-STR IF
          DSR-FN SWAP SB-PERSIST SB-S
        ELSE DROP THEN
        CH-LF SB-PERSIST SB-C
      THEN
    THEN
  LOOP
  SB-PERSIST SB-STR SYS-FILE-WRITE ;

\ Re-subscribe all discovered entity topics when MQTT reconnects
: DISC-ON-MQTT-CONNECTED ( -- )
  MAX-MDESC 0 DO
    I MD-USED@ IF
      I MD-STOP DISC-SUBSCRIBE-IF
      I MD-ATOP DISC-SUBSCRIBE-IF
      I MD-JTOP DISC-SUBSCRIBE-IF
      I MD-BSTAT DISC-SUBSCRIBE-IF
    THEN
  LOOP ;

\ Mark all discovered MQTT entities unavailable on broker disconnect
: DISC-ON-MQTT-DISCONNECTED ( -- )
  MAX-MDESC 0 DO
    I MD-USED@ IF
      I MD-EID ENT-FIND DUP 0>= IF
        ENT-ATTR-GET SCRATCH-B SWAP 1023 MIN DUP >R CMOVE R>
        ES-RESET-CTX
        I MD-EID ES-ID-L ! ES-ID-A !
        S" unavailable" ES-ST-L ! ES-ST-A !
        SCRATCH-B SWAP ES-AT-L ! ES-AT-A !
        ENT-COMMIT DROP DROP DROP
      ELSE DROP THEN
    THEN
  LOOP ;
