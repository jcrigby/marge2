\ forth-ha/src/prelude.fth — Core Forth string, buffer, and utility vocabulary
\ Zero-malloc: all buffers live in the static Forth byte arena.

-1 CONSTANT TRUE
 0 CONSTANT FALSE
32 CONSTANT BL
10 CONSTANT CH-LF
13 CONSTANT CH-CR
34 CONSTANT CH-QT
92 CONSTANT CH-BSL
 9 CONSTANT CH-TAB

: NOT ( x -- flag ) 0= ;
: <= ( a b -- flag ) > 0= ;
: >= ( a b -- flag ) < 0= ;
: 0>= ( n -- flag ) 0 >= ;
: 0<= ( n -- flag ) 0 <= ;
: 0<> ( n -- flag ) 0 <> ;
: WITHIN ( n lo hi -- flag ) OVER - >R - R> U< ;
: 2@ ( addr -- d1 d2 ) DUP CELL + @ SWAP @ ;
: 2! ( d1 d2 addr -- ) SWAP OVER ! CELL + ! ;
: 3DUP ( a b c -- a b c a b c ) DUP 2OVER ROT ;
: CHAR+ ( addr -- addr+1 ) 1+ ;
: CELL+ ( addr -- addr+8 ) CELL + ;
: +!1 ( addr -- ) 1 SWAP +! ;

\ ---- Logging to stderr ----
: LOG-S ( addr u -- ) SYS-LOG-ERR ;
CREATE LOG-NL-BUF 10 C,
: LOG-NL ( -- ) LOG-NL-BUF 1 SYS-LOG-ERR ;
: LOG-LINE ( addr u -- ) LOG-S LOG-NL ;

\ ---- String comparison & scanning ----
: STR= ( a1 u1 a2 u2 -- flag ) COMPARE 0= ;
: STR-CI= ( a1 u1 a2 u2 -- flag ) COMPARE-CI 0= ;

: STR-PREFIX? ( s slen p plen -- flag )
  DUP 3 PICK > IF 2DROP 2DROP FALSE EXIT THEN
  \ ( s slen p plen ) -> compare ( s plen ) with ( p plen )
  >R SWAP DROP R@ SWAP R> COMPARE 0= ;

: STR-SUFFIX? ( s slen p plen -- flag )
  DUP 3 PICK > IF 2DROP 2DROP FALSE EXIT THEN
  \ offset = slen - plen
  >R >R OVER + R@ - R> R> SWAP R@ ( wait: cleaner below )
  2DROP 2DROP FALSE ;

\ Clean variable-assisted suffix/prefix/split helpers (zero stack juggling bugs)
VARIABLE SP-S   VARIABLE SP-SL   VARIABLE SP-P   VARIABLE SP-PL

: PREFIX? ( s slen p plen -- flag )
  SP-PL ! SP-P ! SP-SL ! SP-S !
  SP-PL @ SP-SL @ > IF FALSE EXIT THEN
  SP-S @ SP-PL @ SP-P @ SP-PL @ COMPARE 0= ;

: SUFFIX? ( s slen p plen -- flag )
  SP-PL ! SP-P ! SP-SL ! SP-S !
  SP-PL @ SP-SL @ > IF FALSE EXIT THEN
  SP-S @ SP-SL @ SP-PL @ - + SP-PL @ SP-P @ SP-PL @ COMPARE 0= ;

: PREFIX-CI? ( s slen p plen -- flag )
  SP-PL ! SP-P ! SP-SL ! SP-S !
  SP-PL @ SP-SL @ > IF FALSE EXIT THEN
  SP-S @ SP-PL @ SP-P @ SP-PL @ COMPARE-CI 0= ;

VARIABLE SFC-CH
: STR-FIND-CH ( s u ch -- idx|-1 )
  SFC-CH !
  0 ?DO
    DUP I + C@ SFC-CH @ = IF DROP I UNLOOP EXIT THEN
  LOOP
  DROP -1 ;

: STR-RFIND-CH ( s u ch -- idx|-1 )
  >R DUP 0= IF 2DROP R> DROP -1 EXIT THEN
  1- BEGIN DUP 0>= WHILE
    2DUP + C@ R@ = IF NIP R> DROP EXIT THEN
    1-
  REPEAT
  2DROP R> DROP -1 ;

: IS-WS? ( c -- flag )
  DUP 32 = OVER 9 = OR OVER 10 = OR SWAP 13 = OR ;

: STR-TRIM ( s u -- s' u' )
  BEGIN DUP 0> WHILE
    OVER C@ IS-WS? IF 1- SWAP 1+ SWAP ELSE
      BEGIN DUP 0> WHILE
        2DUP 1- + C@ IS-WS? IF 1- ELSE EXIT THEN
      REPEAT EXIT
    THEN
  REPEAT ;

: STR-ADV ( addr u n -- addr+n u-n )
  DUP >R - SWAP R> + SWAP ;

: TO-LOWER ( c -- c' )
  DUP [CHAR] A [CHAR] Z 1+ WITHIN IF 32 + THEN ;

: IS-ALNUM? ( c -- flag )
  DUP [CHAR] a [CHAR] z 1+ WITHIN
  OVER [CHAR] A [CHAR] Z 1+ WITHIN OR
  SWAP [CHAR] 0 [CHAR] 9 1+ WITHIN OR ;

: HEX-VAL ( c -- n|-1 )
  DUP [CHAR] 0 [CHAR] 9 1+ WITHIN IF [CHAR] 0 - EXIT THEN
  DUP [CHAR] a [CHAR] f 1+ WITHIN IF [CHAR] a - 10 + EXIT THEN
  DUP [CHAR] A [CHAR] F 1+ WITHIN IF [CHAR] A - 10 + EXIT THEN
  DROP -1 ;

\ ---- StrBuf: 3-cell descriptor [base, cap, len] ----
: SB-BASE ( sb -- addr ) @ ;
: SB-CAP  ( sb -- cap )  CELL + @ ;
: SB-LEN  ( sb -- len )  2 CELLS + @ ;
: SB-LEN! ( len sb -- )  2 CELLS + ! ;
: SB-RESET ( sb -- )     0 SWAP 2 CELLS + ! ;
: SB-STR  ( sb -- addr u ) DUP SB-BASE SWAP SB-LEN ;

: DEF-SB ( cap "name" -- )
  CREATE
    HERE 3 CELLS + ,      \ base
    DUP ,                  \ cap
    0 ,                    \ len
    ALLOT ;

: SB-C ( ch sb -- )
  DUP SB-LEN OVER SB-CAP < IF
    DUP SB-BASE OVER SB-LEN + ROT SWAP C!
    1 SWAP 2 CELLS + +!
  ELSE
    2DROP
  THEN ;

VARIABLE SBS-SB   VARIABLE SBS-SRC   VARIABLE SBS-LEN
: SB-S ( addr u sb -- )
  SBS-SB ! SBS-LEN ! SBS-SRC !
  SBS-LEN @ 0<= IF EXIT THEN
  SBS-SB @ SB-CAP SBS-SB @ SB-LEN -
  DUP 0<= IF DROP EXIT THEN
  SBS-LEN @ MIN SBS-LEN !
  SBS-SRC @ SBS-SB @ SB-BASE SBS-SB @ SB-LEN + SBS-LEN @ CMOVE
  SBS-LEN @ SBS-SB @ 2 CELLS + +! ;

\ Append signed integer in decimal to StrBuf
32 BUFFER: NUM-FMT-BUF
VARIABLE NF-NEG   VARIABLE NF-POS
: SB-INT ( n sb -- )
  >R
  DUP 0= IF DROP [CHAR] 0 R> SB-C EXIT THEN
  DUP 0< IF TRUE NF-NEG ! NEGATE ELSE FALSE NF-NEG ! THEN
  32 NF-POS !
  BEGIN DUP 0> WHILE
    10 /MOD SWAP [CHAR] 0 +
    NF-POS @ 1- DUP NF-POS ! NUM-FMT-BUF + C!
  REPEAT DROP
  NF-NEG @ IF [CHAR] - R@ SB-C THEN
  NUM-FMT-BUF NF-POS @ + 32 NF-POS @ - R> SB-S ;

\ Append JSON-escaped string body (without surrounding quotes)
VARIABLE SJE-SB
: SB-JESC ( addr u sb -- )
  SJE-SB !
  0 ?DO
    DUP I + C@
    DUP CH-QT = IF DROP CH-BSL SJE-SB @ SB-C CH-QT SJE-SB @ SB-C ELSE
    DUP CH-BSL = IF DROP CH-BSL SJE-SB @ SB-C CH-BSL SJE-SB @ SB-C ELSE
    DUP CH-LF = IF DROP S" \n" SJE-SB @ SB-S ELSE
    DUP CH-CR = IF DROP S" \r" SJE-SB @ SB-S ELSE
    DUP CH-TAB = IF DROP S" \t" SJE-SB @ SB-S ELSE
    DUP 8 = IF DROP S" \b" SJE-SB @ SB-S ELSE
    DUP 12 = IF DROP S" \f" SJE-SB @ SB-S ELSE
    DUP 32 < IF
      S" \u00" SJE-SB @ SB-S
      DUP 4 RSHIFT 15 AND DUP 10 < IF [CHAR] 0 + ELSE 10 - [CHAR] a + THEN SJE-SB @ SB-C
      15 AND DUP 10 < IF [CHAR] 0 + ELSE 10 - [CHAR] a + THEN SJE-SB @ SB-C
    ELSE
      SJE-SB @ SB-C
    THEN THEN THEN THEN THEN THEN THEN THEN
  LOOP DROP ;

: SB-JSTR ( addr u sb -- )
  >R CH-QT R@ SB-C
  R@ SB-JESC
  CH-QT R> SB-C ;

: SB-BOOL ( flag sb -- )
  SWAP IF S" true" ELSE S" false" THEN ROT SB-S ;

: SB-KV-STR ( k ku v vu sb -- )
  >R 2SWAP R@ SB-JSTR [CHAR] : R@ SB-C R> SB-JSTR ;

: SB-KV-RAW ( k ku v vu sb -- )
  >R 2SWAP R@ SB-JSTR [CHAR] : R@ SB-C R> SB-S ;

: SB-KV-INT ( k ku n sb -- )
  >R -ROT R@ SB-JSTR [CHAR] : R@ SB-C R> SB-INT ;

: SB-KV-BOOL ( k ku flag sb -- )
  >R -ROT R@ SB-JSTR [CHAR] : R@ SB-C R> SB-BOOL ;

\ Append lowercased string
VARIABLE SLW-SB
: SB-LOWER ( addr u sb -- )
  SLW-SB !
  0 ?DO DUP I + C@ TO-LOWER SLW-SB @ SB-C LOOP DROP ;

\ Home Assistant slugify into a StrBuf:
\ ASCII alnum -> lowercase; UTF-8 Latin-1 (C3 xx) transliterated; else '_' (collapsed, trimmed)
VARIABLE SLG-SB   VARIABLE SLG-PREV   VARIABLE SLG-START
VARIABLE SLG-S    VARIABLE SLG-L      VARIABLE SLG-I

: SLG-EMIT ( c -- ) SLG-SB @ SB-C  FALSE SLG-PREV ! ;

: SLG-UTF8-C3 ( b2 -- handled? )
  \ À-Å (0x80-0x85), à-å (0xA0-0xA5) -> a
  DUP 0x80 0x86 WITHIN OVER 0xA0 0xA6 WITHIN OR IF DROP [CHAR] a SLG-EMIT TRUE EXIT THEN
  \ Ç (0x87), ç (0xA7) -> c
  DUP 0x87 = OVER 0xA7 = OR IF DROP [CHAR] c SLG-EMIT TRUE EXIT THEN
  \ È-Ë (0x88-0x8B), è-ë (0xA8-0xAB) -> e
  DUP 0x88 0x8C WITHIN OVER 0xA8 0xAC WITHIN OR IF DROP [CHAR] e SLG-EMIT TRUE EXIT THEN
  \ Ì-Ï (0x8C-0x8F), ì-ï (0xAC-0xAF) -> i
  DUP 0x8C 0x90 WITHIN OVER 0xAC 0xB0 WITHIN OR IF DROP [CHAR] i SLG-EMIT TRUE EXIT THEN
  \ Ñ (0x91), ñ (0xB1) -> n
  DUP 0x91 = OVER 0xB1 = OR IF DROP [CHAR] n SLG-EMIT TRUE EXIT THEN
  \ Ò-Ö, Ø (0x92-0x96, 0x98), ò-ö, ø (0xB2-0xB6, 0xB8) -> o
  DUP 0x92 0x97 WITHIN OVER 0xB2 0xB7 WITHIN OR OVER 0x98 = OR OVER 0xB8 = OR IF DROP [CHAR] o SLG-EMIT TRUE EXIT THEN
  \ Ù-Ü (0x99-0x9C), ù-ü (0xB9-0xBC) -> u
  DUP 0x99 0x9D WITHIN OVER 0xB9 0xBD WITHIN OR IF DROP [CHAR] u SLG-EMIT TRUE EXIT THEN
  \ Ý, ý, ÿ (0x9D, 0xBD, 0xBF) -> y
  DUP 0x9D = OVER 0xBD = OR OVER 0xBF = OR IF DROP [CHAR] y SLG-EMIT TRUE EXIT THEN
  \ ß (0x9F) -> ss
  DUP 0x9F = IF DROP [CHAR] s SLG-EMIT [CHAR] s SLG-EMIT TRUE EXIT THEN
  DROP FALSE ;

: SB-SLUG ( addr u sb -- )
  DUP SB-LEN SLG-START !
  SLG-SB !  SLG-L !  SLG-S !
  TRUE SLG-PREV !  0 SLG-I !
  BEGIN SLG-I @ SLG-L @ < WHILE
    SLG-S @ SLG-I @ + C@
    DUP IS-ALNUM? IF
      TO-LOWER SLG-EMIT  1 SLG-I +!
    ELSE DUP 0xC3 = SLG-I @ 1+ SLG-L @ < AND IF
      DROP
      SLG-S @ SLG-I @ 1+ + C@ SLG-UTF8-C3 0= IF
        SLG-PREV @ 0= IF [CHAR] _ SLG-SB @ SB-C TRUE SLG-PREV ! THEN
      THEN
      2 SLG-I +!
    ELSE
      DROP
      SLG-PREV @ 0= IF
        [CHAR] _ SLG-SB @ SB-C
        TRUE SLG-PREV !
      THEN
      1 SLG-I +!
    THEN THEN
  REPEAT
  SLG-SB @ SB-LEN SLG-START @ > IF
    SLG-SB @ SB-BASE SLG-SB @ SB-LEN 1- + C@ [CHAR] _ = IF
      SLG-SB @ SB-LEN 1- SLG-SB @ SB-LEN!
    THEN
  THEN ;

\ Copy string into fixed slot (data-addr, len-addr, cap)
: SLOT-SET ( src u data-addr len-addr cap -- )
  ROT >R ROT MIN DUP R> ! ( src data-addr n )
  CMOVE ;

: SLOT-GET ( data-addr len-addr -- addr u )
  @ ;

\ Shared scratch buffers (zero-malloc)
65536 DEF-SB SB-HTTP-OUT
32768 DEF-SB SB-WS-OUT
16384 DEF-SB SB-EVT-OUT
16384 DEF-SB SB-MQTT-OUT
 8192 DEF-SB SB-TMP1
 8192 DEF-SB SB-TMP2
 4096 DEF-SB SB-TMP3
 2048 DEF-SB SB-TMP4

1024 BUFFER: SCRATCH-A
1024 BUFFER: SCRATCH-B
 256 BUFFER: SCRATCH-C
 256 BUFFER: SCRATCH-D

\ Format current UTC timestamp into dst cap -> len
: NOW-UTC ( dst cap -- len )
  >R >R SYS-NOW-NS R> R> SYS-WALL-UTC ;

\ Check valid HA entity_id: domain.object_id, both non-empty, lowercase alnum/_
VARIABLE VE-S   VARIABLE VE-L   VARIABLE VE-DOT
: VALID-ENTITY-ID? ( addr u -- flag )
  VE-L ! VE-S !
  VE-L @ 3 < IF FALSE EXIT THEN
  VE-S @ VE-L @ [CHAR] . STR-FIND-CH DUP 0<= IF DROP FALSE EXIT THEN
  DUP VE-L @ 1- >= IF DROP FALSE EXIT THEN
  VE-DOT !
  \ Verify no second dot and only [a-z0-9_]
  VE-L @ 0 DO
    I VE-DOT @ <> IF
      VE-S @ I + C@
      DUP [CHAR] a [CHAR] z 1+ WITHIN
      OVER [CHAR] 0 [CHAR] 9 1+ WITHIN OR
      SWAP [CHAR] _ = OR
      0= IF FALSE UNLOOP EXIT THEN
    THEN
  LOOP
  TRUE ;
