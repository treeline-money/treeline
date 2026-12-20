#!/usr/bin/env python3
"""Verify a Tauri updater signature (minisign, Ed25519) with only the stdlib.

Usage: python3 -I scripts/verify_update_signature.py FILE SIGNATURE PUBKEY

SIGNATURE is the `signature` string from latest*.json (base64 of a minisign
.sig file). PUBKEY is `plugins.updater.pubkey` from tauri.conf.json (base64 of
a minisign public key file). Exits 0 if the file's signature is valid.

Ed25519 verification follows RFC 8032 section 5.1.7 (slow but dependency-free).
"""

import base64
import hashlib
import sys

P = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, P - 2, P) % P
SQRT_M1 = pow(2, (P - 1) // 4, P)


def _add(a, b):
    x1, y1, z1, t1 = a
    x2, y2, z2, t2 = b
    A = (y1 - x1) * (y2 - x2) % P
    B = (y1 + x1) * (y2 + x2) % P
    C = t1 * 2 * D * t2 % P
    Dd = z1 * 2 * z2 % P
    E, F, G, H = B - A, Dd - C, Dd + C, B + A
    return (E * F % P, G * H % P, F * G % P, E * H % P)


def _mul(s, pt):
    q = (0, 1, 1, 0)
    while s:
        if s & 1:
            q = _add(q, pt)
        pt = _add(pt, pt)
        s >>= 1
    return q


def _equal(a, b):
    return (a[0] * b[2] - b[0] * a[2]) % P == 0 and (a[1] * b[2] - b[1] * a[2]) % P == 0


def _recover_x(y, sign):
    if y >= P:
        return None
    x2 = (y * y - 1) * pow(D * y * y + 1, P - 2, P) % P
    if x2 == 0:
        return None if sign else 0
    x = pow(x2, (P + 3) // 8, P)
    if (x * x - x2) % P:
        x = x * SQRT_M1 % P
    if (x * x - x2) % P:
        return None
    if (x & 1) != sign:
        x = P - x
    return x


def _decompress(b):
    y = int.from_bytes(b, "little")
    sign = y >> 255
    y &= (1 << 255) - 1
    x = _recover_x(y, sign)
    return None if x is None else (x, y, 1, x * y % P)


GY = 4 * pow(5, P - 2, P) % P
G = (_recover_x(GY, 0), GY, 1, _recover_x(GY, 0) * GY % P)


def ed25519_verify(public, msg, sig):
    if len(public) != 32 or len(sig) != 64:
        return False
    A = _decompress(public)
    R = _decompress(sig[:32])
    s = int.from_bytes(sig[32:], "little")
    if A is None or R is None or s >= L:
        return False
    h = int.from_bytes(hashlib.sha512(sig[:32] + public + msg).digest(), "little") % L
    return _equal(_mul(s, G), _add(R, _mul(h, A)))


def _lines(b64):
    return base64.b64decode(b64).decode().splitlines()


def verify(path, signature_b64, pubkey_b64):
    pk_line = [l for l in _lines(pubkey_b64) if not l.startswith("untrusted comment:")][0]
    pk = base64.b64decode(pk_line)
    assert pk[:2] == b"Ed", "unexpected public key algorithm"
    key_id, public = pk[2:10], pk[10:42]

    lines = [l for l in _lines(signature_b64) if l.strip()]
    sig_blob = base64.b64decode(lines[1])
    trusted_comment = lines[2].removeprefix("trusted comment: ").encode()
    global_sig = base64.b64decode(lines[3])
    alg, sig_key_id, sig = sig_blob[:2], sig_blob[2:10], sig_blob[10:74]
    if sig_key_id != key_id:
        return False, "signed with a different key"

    with open(path, "rb") as f:
        data = f.read()
    if alg == b"ED":  # prehashed
        msg = hashlib.blake2b(data, digest_size=64).digest()
    elif alg == b"Ed":
        msg = data
    else:
        return False, f"unknown signature algorithm {alg!r}"
    if not ed25519_verify(public, msg, sig):
        return False, "file signature invalid"
    if not ed25519_verify(public, sig + trusted_comment, global_sig):
        return False, "trusted comment signature invalid"
    return True, "valid"


if __name__ == "__main__":
    ok, why = verify(sys.argv[1], sys.argv[2], sys.argv[3])
    print(why)
    sys.exit(0 if ok else 1)
