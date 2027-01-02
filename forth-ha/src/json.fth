\ forth-ha/src/json.fth — Pure Forth JSON parser, path lookup, unescaper & object merger
\ Zero-malloc: parses JSON directly in-place over Forth byte buffers.

0 CONSTANT JK-NONE
1 CONSTANT JK-STR
2 CONSTANT JK-NUM
3 CONSTANT JK-BOOL
4 CONSTANT JK-NULL
5 CONSTANT JK-OBJ
6 CONSTANT JK-ARR

: J-SKIP-WS ( addr len -- addr' len' )
  BEGIN DUP 0> WHILE
    OVER C@ IS-WS? IF 1- SWAP 1+ SWAP ELSE EXIT THEN
  REPEAT ;

\ Skip a JSON string starting at opening '"' (returns pos after closing '"', ok)
: J-SKIP-STR ( addr len -- addr' len' ok )
  DUP 0<= IF FALSE EXIT THEN
  OVER C@ CH-QT <> IF FALSE EXIT THEN
  1- SWAP 1+ SWAP
  BEGIN DUP 0> WHILE
    OVER C@
    DUP CH-QT = IF DROP 1- SWAP 1+ SWAP TRUE EXIT THEN
    CH-BSL = IF
      1- SWAP 1+ SWAP
      DUP 0<= IF FALSE EXIT THEN
    THEN
    1- SWAP 1+ SWAP
  REPEAT
  FALSE ;

\ Skip a JSON primitive (number, true, false, null)
: J-DELIM? ( c -- flag )
  DUP IS-WS? OVER [CHAR] , = OR OVER [CHAR] } = OR OVER [CHAR] ] = OR SWAP [CHAR] : = OR ;

: J-SKIP-PRIM ( addr len -- addr' len' ok )
  DUP 0<= IF FALSE EXIT THEN
  0 >R
  BEGIN DUP 0> WHILE
    OVER C@ J-DELIM? IF R> 0> EXIT THEN
    1- SWAP 1+ SWAP
    R> 1+ >R
  REPEAT
  R> 0> ;

\ Skip any JSON value (recursive for nested objects & arrays)
\ Stack: ( addr len -- addr' len' ok )
: J-SKIP-VAL ( addr len -- addr' len' ok )
  J-SKIP-WS
  DUP 0<= IF FALSE EXIT THEN
  OVER C@
  DUP CH-QT = IF DROP J-SKIP-STR EXIT THEN
  DUP [CHAR] { = IF
    DROP 1- SWAP 1+ SWAP J-SKIP-WS
    DUP 0<= IF FALSE EXIT THEN
    OVER C@ [CHAR] } = IF 1- SWAP 1+ SWAP TRUE EXIT THEN
    BEGIN
      J-SKIP-WS J-SKIP-STR 0= IF FALSE EXIT THEN
      J-SKIP-WS DUP 0<= IF FALSE EXIT THEN
      OVER C@ [CHAR] : <> IF FALSE EXIT THEN
      1- SWAP 1+ SWAP
      RECURSE 0= IF FALSE EXIT THEN
      J-SKIP-WS DUP 0<= IF FALSE EXIT THEN
      OVER C@
      DUP [CHAR] } = IF DROP 1- SWAP 1+ SWAP TRUE EXIT THEN
      [CHAR] , <> IF FALSE EXIT THEN
      1- SWAP 1+ SWAP
    AGAIN
  THEN
  DUP [CHAR] [ = IF
    DROP 1- SWAP 1+ SWAP J-SKIP-WS
    DUP 0<= IF FALSE EXIT THEN
    OVER C@ [CHAR] ] = IF 1- SWAP 1+ SWAP TRUE EXIT THEN
    BEGIN
      RECURSE 0= IF FALSE EXIT THEN
      J-SKIP-WS DUP 0<= IF FALSE EXIT THEN
      OVER C@
      DUP [CHAR] ] = IF DROP 1- SWAP 1+ SWAP TRUE EXIT THEN
      [CHAR] , <> IF FALSE EXIT THEN
      1- SWAP 1+ SWAP
    AGAIN
  THEN
  DROP J-SKIP-PRIM ;

\ Determine kind of JSON value starting at (addr len) after ws
: J-KIND ( addr len -- kind )
  J-SKIP-WS DUP 0<= IF 2DROP JK-NONE EXIT THEN
  OVER C@
  DUP CH-QT = IF 2DROP DROP JK-STR EXIT THEN
  DUP [CHAR] { = IF 2DROP DROP JK-OBJ EXIT THEN
  DUP [CHAR] [ = IF 2DROP DROP JK-ARR EXIT THEN
  DUP [CHAR] t = OVER [CHAR] f = OR IF 2DROP DROP JK-BOOL EXIT THEN
  DUP [CHAR] n = IF 2DROP DROP JK-NULL EXIT THEN
  DUP [CHAR] - = SWAP [CHAR] 0 [CHAR] 9 1+ WITHIN OR IF 2DROP JK-NUM EXIT THEN
  2DROP JK-NONE ;

\ Unescape a JSON string body (without outer quotes) into dst cap -> dlen
\ Handles \", \\, \/, \b, \f, \n, \r, \t, and \uXXXX -> UTF-8
VARIABLE JU-SRC  VARIABLE JU-SLEN  VARIABLE JU-DST  VARIABLE JU-CAP  VARIABLE JU-OUT
VARIABLE JU-I    VARIABLE JU-CP

: JU-PUT ( c -- )
  JU-OUT @ JU-CAP @ < IF
    JU-DST @ JU-OUT @ + C!
    1 JU-OUT +!
  ELSE DROP THEN ;

: JU-PUT-UTF8 ( cp -- )
  DUP 128 < IF JU-PUT EXIT THEN
  DUP 2048 < IF
    DUP 6 RSHIFT 192 OR JU-PUT
    63 AND 128 OR JU-PUT EXIT
  THEN
  DUP 12 RSHIFT 224 OR JU-PUT
  DUP 6 RSHIFT 63 AND 128 OR JU-PUT
  63 AND 128 OR JU-PUT ;

: JU-HEX4 ( idx -- cp ok )
  DUP 4 + JU-SLEN @ > IF DROP 0 FALSE EXIT THEN
  0 JU-CP !
  4 0 DO
    JU-SRC @ OVER I + + C@ HEX-VAL
    DUP 0< IF 2DROP 0 FALSE UNLOOP EXIT THEN
    JU-CP @ 4 LSHIFT OR JU-CP !
  LOOP
  DROP JU-CP @ TRUE ;

: J-UNESC ( src slen dst cap -- dlen )
  JU-CAP ! JU-DST ! JU-SLEN ! JU-SRC !
  0 JU-OUT !  0 JU-I !
  BEGIN JU-I @ JU-SLEN @ < WHILE
    JU-SRC @ JU-I @ + C@
    DUP CH-BSL = IF
      DROP 1 JU-I +!
      JU-I @ JU-SLEN @ < IF
        JU-SRC @ JU-I @ + C@
        DUP CH-QT = IF DROP CH-QT JU-PUT 1 JU-I +! ELSE
        DUP CH-BSL = IF DROP CH-BSL JU-PUT 1 JU-I +! ELSE
        DUP [CHAR] / = IF DROP [CHAR] / JU-PUT 1 JU-I +! ELSE
        DUP [CHAR] b = IF DROP 8 JU-PUT 1 JU-I +! ELSE
        DUP [CHAR] f = IF DROP 12 JU-PUT 1 JU-I +! ELSE
        DUP [CHAR] n = IF DROP 10 JU-PUT 1 JU-I +! ELSE
        DUP [CHAR] r = IF DROP 13 JU-PUT 1 JU-I +! ELSE
        DUP [CHAR] t = IF DROP 9 JU-PUT 1 JU-I +! ELSE
        DUP [CHAR] u = IF
          DROP 1 JU-I +!
          JU-I @ JU-HEX4 IF
            JU-PUT-UTF8 4 JU-I +!
          ELSE DROP THEN
        ELSE
          JU-PUT 1 JU-I +!
        THEN THEN THEN THEN THEN THEN THEN THEN THEN
      THEN
    ELSE
      JU-PUT 1 JU-I +!
    THEN
  REPEAT
  JU-OUT @ ;

\ J-GET: find top-level key in JSON object
\ ( obj olen key klen -- vaddr vlen kind )
\ For JK-STR, vaddr/vlen is the RAW inner string (quotes stripped; unescape with J-UNESC).
\ For JK-OBJ / JK-ARR / JK-NUM / JK-BOOL / JK-NULL, vaddr/vlen is the exact raw JSON slice.
VARIABLE JG-KEY  VARIABLE JG-KLEN
VARIABLE JG-KA   VARIABLE JG-KL
VARIABLE JG-VA   VARIABLE JG-VL
512 BUFFER: JG-KBUF

: J-GET ( obj olen key klen -- vaddr vlen kind )
  JG-KLEN ! JG-KEY !
  J-SKIP-WS
  DUP 0<= IF 2DROP 0 0 JK-NONE EXIT THEN
  OVER C@ [CHAR] { <> IF 2DROP 0 0 JK-NONE EXIT THEN
  1- SWAP 1+ SWAP J-SKIP-WS
  DUP 0<= IF 2DROP 0 0 JK-NONE EXIT THEN
  OVER C@ [CHAR] } = IF 2DROP 0 0 JK-NONE EXIT THEN
  BEGIN
    J-SKIP-WS
    OVER 1+ JG-KA !
    J-SKIP-STR 0= IF 2DROP 0 0 JK-NONE EXIT THEN
    \ key raw len = (new_addr - 1) - JG-KA
    OVER 1- JG-KA @ - JG-KL !
    J-SKIP-WS DUP 0<= IF 2DROP 0 0 JK-NONE EXIT THEN
    OVER C@ [CHAR] : <> IF 2DROP 0 0 JK-NONE EXIT THEN
    1- SWAP 1+ SWAP J-SKIP-WS
    OVER JG-VA !
    J-SKIP-VAL 0= IF 2DROP 0 0 JK-NONE EXIT THEN
    OVER JG-VA @ - JG-VL !
    \ Compare unescaped key with target key
    JG-KA @ JG-KL @ JG-KBUF 512 J-UNESC
    JG-KBUF SWAP JG-KEY @ JG-KLEN @ STR= IF
      2DROP
      JG-VA @ JG-VL @ J-KIND
      DUP JK-STR = IF
        DROP JG-VA @ 1+ JG-VL @ 2 - JK-STR EXIT
      THEN
      >R JG-VA @ JG-VL @ R> EXIT
    THEN
    J-SKIP-WS DUP 0<= IF 2DROP 0 0 JK-NONE EXIT THEN
    OVER C@
    DUP [CHAR] } = IF DROP 2DROP 0 0 JK-NONE EXIT THEN
    [CHAR] , <> IF 2DROP 0 0 JK-NONE EXIT THEN
    1- SWAP 1+ SWAP
  AGAIN ;

\ Convenience: J-GET-STR ( obj olen key klen dst cap -- dlen found )
VARIABLE JGS-DST  VARIABLE JGS-CAP
: J-GET-STR ( obj olen key klen dst cap -- dlen found )
  JGS-CAP ! JGS-DST !
  J-GET
  DUP JK-STR = IF
    DROP JGS-DST @ JGS-CAP @ J-UNESC TRUE EXIT
  THEN
  2DROP DROP 0 FALSE ;

\ Convenience: J-GET-STR-OR-PRIM ( obj olen key klen dst cap -- dlen found )
\ Converts JSON string, number, or bool into text string (null/missing -> false)
: J-GET-SCALAR ( obj olen key klen dst cap -- dlen found )
  JGS-CAP ! JGS-DST !
  J-GET
  DUP JK-STR = IF
    DROP JGS-DST @ JGS-CAP @ J-UNESC TRUE EXIT
  THEN
  DUP JK-NUM = OVER JK-BOOL = OR IF
    DROP JGS-CAP @ MIN DUP >R JGS-DST @ SWAP CMOVE R> TRUE EXIT
  THEN
  2DROP DROP 0 FALSE ;

\ Convenience: J-GET-INT ( obj olen key klen -- n found )
: J-GET-INT ( obj olen key klen -- n found )
  J-GET
  DUP JK-NUM = OVER JK-STR = OR IF
    DROP PARSE-NUM EXIT
  THEN
  2DROP DROP 0 FALSE ;

\ Convenience: J-GET-BOOL ( obj olen key klen -- flag found )
: J-GET-BOOL ( obj olen key klen -- flag found )
  J-GET
  JK-BOOL = IF
    S" true" STR= TRUE EXIT
  THEN
  2DROP FALSE FALSE ;

\ J-ARRAY-NTH: ( arr alen idx -- vaddr vlen kind )
VARIABLE JAN-IDX  VARIABLE JAN-CUR  VARIABLE JAN-VA  VARIABLE JAN-VL
: J-ARRAY-NTH ( arr alen idx -- vaddr vlen kind )
  JAN-IDX !  0 JAN-CUR !
  J-SKIP-WS
  DUP 0<= IF 2DROP 0 0 JK-NONE EXIT THEN
  OVER C@ [CHAR] [ <> IF 2DROP 0 0 JK-NONE EXIT THEN
  1- SWAP 1+ SWAP J-SKIP-WS
  DUP 0<= IF 2DROP 0 0 JK-NONE EXIT THEN
  OVER C@ [CHAR] ] = IF 2DROP 0 0 JK-NONE EXIT THEN
  BEGIN
    J-SKIP-WS
    OVER JAN-VA !
    J-SKIP-VAL 0= IF 2DROP 0 0 JK-NONE EXIT THEN
    OVER JAN-VA @ - JAN-VL !
    JAN-CUR @ JAN-IDX @ = IF
      2DROP
      JAN-VA @ JAN-VL @ J-KIND
      DUP JK-STR = IF DROP JAN-VA @ 1+ JAN-VL @ 2 - JK-STR EXIT THEN
      >R JAN-VA @ JAN-VL @ R> EXIT
    THEN
    1 JAN-CUR +!
    J-SKIP-WS DUP 0<= IF 2DROP 0 0 JK-NONE EXIT THEN
    OVER C@
    DUP [CHAR] ] = IF DROP 2DROP 0 0 JK-NONE EXIT THEN
    [CHAR] , <> IF 2DROP 0 0 JK-NONE EXIT THEN
    1- SWAP 1+ SWAP
  AGAIN ;

\ J-ARRAY-LEN: ( arr alen -- count )
VARIABLE JAL-CNT
: J-ARRAY-LEN ( arr alen -- count )
  0 JAL-CNT !
  J-SKIP-WS
  DUP 0<= IF 2DROP 0 EXIT THEN
  OVER C@ [CHAR] [ <> IF 2DROP 0 EXIT THEN
  1- SWAP 1+ SWAP J-SKIP-WS
  DUP 0<= IF 2DROP 0 EXIT THEN
  OVER C@ [CHAR] ] = IF 2DROP 0 EXIT THEN
  BEGIN
    J-SKIP-VAL 0= IF 2DROP JAL-CNT @ EXIT THEN
    1 JAL-CNT +!
    J-SKIP-WS DUP 0<= IF 2DROP JAL-CNT @ EXIT THEN
    OVER C@
    DUP [CHAR] ] = IF DROP 2DROP JAL-CNT @ EXIT THEN
    [CHAR] , <> IF 2DROP JAL-CNT @ EXIT THEN
    1- SWAP 1+ SWAP
  AGAIN ;

\ J-GET-PATH: walk dot-separated path (e.g. "a.b.0.c") inside JSON obj/arr
VARIABLE JGP-CURA  VARIABLE JGP-CURL  VARIABLE JGP-CURK
VARIABLE JGP-PA    VARIABLE JGP-PL
VARIABLE JGP-SEGA  VARIABLE JGP-SEGL
: J-GET-PATH ( json jlen path plen -- vaddr vlen kind )
  JGP-PL ! JGP-PA !
  2DUP J-KIND JGP-CURK !  JGP-CURL ! JGP-CURA !
  BEGIN JGP-PL @ 0> WHILE
    JGP-PA @ JGP-PL @ [CHAR] . STR-FIND-CH
    DUP 0< IF
      DROP JGP-PA @ JGP-SEGA !  JGP-PL @ JGP-SEGL !  0 JGP-PL !
    ELSE
      DUP JGP-SEGL !  JGP-PA @ JGP-SEGA !
      1+ DUP JGP-PA +!  NEGATE JGP-PL +!
    THEN
    JGP-CURK @ JK-OBJ = IF
      JGP-CURA @ JGP-CURL @ JGP-SEGA @ JGP-SEGL @ J-GET
      JGP-CURK ! JGP-CURL ! JGP-CURA !
    ELSE JGP-CURK @ JK-ARR = IF
      JGP-SEGA @ JGP-SEGL @ PARSE-NUM IF
        JGP-CURA @ JGP-CURL @ ROT J-ARRAY-NTH
        JGP-CURK ! JGP-CURL ! JGP-CURA !
      ELSE DROP 0 0 JK-NONE EXIT THEN
    ELSE
      0 0 JK-NONE EXIT
    THEN THEN
    JGP-CURK @ JK-NONE = IF 0 0 JK-NONE EXIT THEN
  REPEAT
  JGP-CURA @ JGP-CURL @ JGP-CURK @ ;

\ J-ITER-OBJ: iterate every key/value pair in JSON object, calling xt
\ xt signature: ( key-unesc klen val-raw vlen val-kind -- )
VARIABLE JIO-XT   VARIABLE JIO-KA   VARIABLE JIO-KL
VARIABLE JIO-VA   VARIABLE JIO-VL   VARIABLE JIO-P   VARIABLE JIO-L
256 BUFFER: JIO-KBUF

: J-ITER-OBJ ( obj olen xt -- )
  JIO-XT !
  J-SKIP-WS
  DUP 0<= IF 2DROP EXIT THEN
  OVER C@ [CHAR] { <> IF 2DROP EXIT THEN
  1- SWAP 1+ SWAP J-SKIP-WS
  DUP 0<= IF 2DROP EXIT THEN
  OVER C@ [CHAR] } = IF 2DROP EXIT THEN
  JIO-L ! JIO-P !
  BEGIN
    JIO-P @ JIO-L @ J-SKIP-WS JIO-L ! JIO-P !
    JIO-P @ 1+ JIO-KA !
    JIO-P @ JIO-L @ J-SKIP-STR 0= IF 2DROP EXIT THEN
    OVER 1- JIO-KA @ - JIO-KL !
    J-SKIP-WS DUP 0<= IF 2DROP EXIT THEN
    OVER C@ [CHAR] : <> IF 2DROP EXIT THEN
    1- SWAP 1+ SWAP J-SKIP-WS
    OVER JIO-VA !
    J-SKIP-VAL 0= IF 2DROP EXIT THEN
    OVER JIO-VA @ - JIO-VL !
    JIO-L ! JIO-P !
    \ Invoke callback with unescaped key + raw value + kind
    JIO-KA @ JIO-KL @ JIO-KBUF 256 J-UNESC
    JIO-KBUF SWAP
    JIO-VA @ JIO-VL @ DUP 0> IF
      OVER OVER J-KIND
    ELSE JK-NONE THEN
    JIO-XT @ EXECUTE
    JIO-P @ JIO-L @ J-SKIP-WS
    DUP 0<= IF 2DROP EXIT THEN
    OVER C@
    DUP [CHAR] } = IF DROP 2DROP EXIT THEN
    [CHAR] , <> IF 2DROP EXIT THEN
    1- SWAP 1+ SWAP JIO-L ! JIO-P !
  AGAIN ;

\ J-OBJ-MERGE: merge patch JSON object into base JSON object -> writes to sb
\ Keys present in patch override base; keys only in base are preserved.
VARIABLE JOM-PATCH-A   VARIABLE JOM-PATCH-L   VARIABLE JOM-SB   VARIABLE JOM-CNT

: JOM-EMIT-KV ( ka kl va vl kind -- )
  DROP
  JOM-CNT @ 0> IF [CHAR] , JOM-SB @ SB-C THEN
  1 JOM-CNT +!
  2SWAP JOM-SB @ SB-JSTR
  [CHAR] : JOM-SB @ SB-C
  JOM-SB @ SB-S ;

VARIABLE JOM-KA  VARIABLE JOM-KL  VARIABLE JOM-VA  VARIABLE JOM-VL  VARIABLE JOM-VK
: JOM-BASE-CB ( ka kl va vl kind -- )
  JOM-VK ! JOM-VL ! JOM-VA ! JOM-KL ! JOM-KA !
  JOM-PATCH-A @ JOM-PATCH-L @ JOM-KA @ JOM-KL @ J-GET
  NIP NIP JK-NONE = IF
    JOM-KA @ JOM-KL @ JOM-VA @ JOM-VL @ JOM-VK @ JOM-EMIT-KV
  THEN ;

: J-OBJ-MERGE ( base blen patch plen sb -- )
  JOM-SB !  JOM-PATCH-L ! JOM-PATCH-A !
  0 JOM-CNT !
  [CHAR] { JOM-SB @ SB-C
  ['] JOM-BASE-CB J-ITER-OBJ
  JOM-PATCH-A @ JOM-PATCH-L @ ['] JOM-EMIT-KV J-ITER-OBJ
  [CHAR] } JOM-SB @ SB-C ;
