# Published test vectors

`known_answer_tests.rs` reads these files. One case per line, byte strings in hexadecimal, `-` for
an empty one, `1` if the input must be accepted and `0` if it must be refused.

| File | Lines |
|---|---|
| `ml_dsa.txt` | `dsa-keygen SET seed pk sha3:digest-of-sk` and `dsa-verify SET OK pk message signature`, with the empty context |
| `ml_kem_1024.txt` | `kem-keygen seed ek dk`, `kem-check-ek OK ek`, `kem-decaps-seed OK seed ek c K` |

In `ml_dsa.txt`, `@N` stands for the same field of line `N` (counting from 0), and `:P=XX` after it
for the byte `XX` at position `P`.

Sources: NIST ACVP-Server (keys), C2SP Wycheproof `testvectors_v1` (Apache License 2.0), and cases
at the limits of FIPS 203 and 204 computed for note 000003 of
<https://github.com/anthropics/crypto-notes>, from which the selection is taken. The SLH-DSA values
in the test itself come from note 000014 of the same collection. The FIPS 202 examples are NIST's.
