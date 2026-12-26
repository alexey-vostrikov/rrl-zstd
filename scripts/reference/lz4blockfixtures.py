#!/usr/bin/env python3
"""Builds ruzstd/tests/fixtures/lz4/dict_blocks.bin from liblz4 1.10.0.

Usage:
    cc -O2 -I "$LZ4_SRC/lib" -o /tmp/lz4blocks scripts/reference/lz4blocks.c
    python3 scripts/reference/lz4blockfixtures.py /tmp/lz4blocks \
        ruzstd/tests/fixtures/lz4/dict_blocks.bin

The cases cover external-dictionary and prefix modes, dict_small boundaries
(`ds < BLOCK_SIZE`, `ds < start`, `ds > start`, `ds == BLOCK_SIZE`), the
DISTANCE_MAX edge, and literal/match budget sweeps around exact caps.
"""
import struct, subprocess, sys, os
M=(1<<64)-1
PRIME=889523592379
def h8(b):
    seq=int.from_bytes(b[:8],'little')
    return ((((seq<<24)&M)*PRIME)&M) >> 52
class Rng:
    def __init__(self, seed): self.s=(seed & 0xffffffff) or 1
    def next(self):
        x=self.s
        x ^= (x<<13)&0xffffffff; x ^= x>>17; x ^= (x<<5)&0xffffffff
        self.s=x&0xffffffff; return self.s
    def bytes(self,n): return bytes(self.next()&255 for _ in range(n))

def no_dup4(b):
    seen=set()
    for p in range(len(b)-3):
        w=bytes(b[p:p+4])
        if w in seen: return False
        seen.add(w)
    return True

def make_block(length, markers, seed, forbid_hashes=(), check_after_only=False):
    """Random block with 8-byte markers at offsets. Windows after each marker
    must not share its hash; forbidden hashes may not appear in checked windows.
    For small blocks every window is checked; large blocks only windows after
    the marker need to avoid overwriting the marker's hash."""
    forbid=set(forbid_hashes)
    marker_hashes={p:h8(m) for p,m in markers.items()}
    for attempt in range(50000):
        r=Rng(seed+attempt*7919)
        b=bytearray(r.bytes(length))
        for off,m in markers.items():
            b[off:off+8]=m
        ok=True
        for off,m in markers.items():
            if h8(m) in forbid: ok=False; break
        if not ok: continue
        # marker hashes must be distinct if both needed
        if len(set(marker_hashes.values())) != len(marker_hashes): continue
        start_pos = min(markers) if (markers and check_after_only) else 0
        for p in range(start_pos, length-7):
            hv=h8(b[p:p+8])
            if hv in forbid:
                ok=False; break
            if hv in marker_hashes.values() and marker_hashes.get(p)!=hv:
                # fail only if p is not the marker owning hv
                owners=[o for o,hv0 in marker_hashes.items() if hv0==hv]
                if owners != [p]:
                    ok=False; break
        if not ok: continue
        if not no_dup4(b):
            continue
        return bytes(b)
    raise RuntimeError(f"make_block failed len={length} markers={list(markers)} seed={seed}")

def choose_markers(n, seed, forbid=()):
    r=Rng(seed); res=[]; used=set(forbid)
    while len(res)<n:
        m=r.bytes(8); hv=h8(m)
        if hv not in used:
            used.add(hv); res.append(m)
    return res

records=[]
def add_seq(name, blocks, mode=0):
    records.append(('seq', name, [(d,s,c,a,mode) for d,s,c,a in blocks]))
def add_sweep(name, src, dict=b'', accel=1, cap_hi=None):
    if cap_hi is None: cap_hi=len(src)+80
    records.append(('sweep', name, dict, src, accel, 0, cap_hi))

# 1. small lengths
for patname, fn in [
    ('a', lambda n: bytes([65])*n),
    ('abcd', lambda n: bytes([65+(i%4) for i in range(n)])),
    ('lcg', lambda n, s=5: Rng(s).bytes(n)),
]:
    for n in range(1, 33):
        add_seq(f'small-{patname}-{n}', [(b'', fn(n), n+32, 1)])

# 2. MIN_LENGTH side effect at len 12 when start > 0
Q=choose_markers(1, 9001)[0]
b0=make_block(32, {}, 101, forbid_hashes=[h8(Q)])
r=Rng(102); b1b=bytearray(r.bytes(12)); b1b[0:8]=Q; b1=bytes(b1b)
b2=make_block(40, {5:Q}, 103)
add_seq('minlen-12-state', [
    (b'', b0, len(b0)-1, 1),
    (b'', b1, len(b1)-1, 1),
    (b1, b2, len(b2)+32, 1),
])

# 3. dictionary valid match > prefix and immediate next_match
P,Q=choose_markers(2, 2001)
d1=make_block(128, {}, 201, forbid_hashes=[h8(P),h8(Q)])
d2=make_block(128, {16:P, 40:Q}, 202)
# ensure P match ends after 8 bytes: d2[24] != Q[0]
if d2[24]==Q[0]: raise RuntimeError('d2 stop P')
# Q match stops: byte at 56 chosen later b3[21] != d2[56]
Qbad=bytes([Q[i] if i<5 else (Q[i]^0xff if i==5 else Q[i]) for i in range(8)])
for att in range(100):
    # P is a full 8-byte match; Q matches only its first five bytes so skipping the
    # next-match candidate cannot be recovered by catch-up from the following position.
    b3=make_block(40, {5:P, 13:Qbad}, 203+att)
    if b3[13]!=d2[24] and b3[13:18]==Q[:5]:
        break
else: raise RuntimeError('b3')
add_seq('dict-valid-next', [
    (b'', d1, len(d1)-1, 1),
    (d1, d2, len(d2)+32, 1),
    (d2, b3, len(b3)+32, 1),
])

# 4. exact prefix boundary
Pd=choose_markers(1, 2101)[0]
d1=make_block(128, {}, 211, forbid_hashes=[h8(Pd)])
d2=make_block(128, {0:Pd}, 212)
Pdbad=bytes([Pd[i] if i<5 else (Pd[i]^0xff if i==5 else Pd[i]) for i in range(8)])
# Make the 6th byte differ from every following marker byte too.
while Pdbad[5] in Pd[6:8]:
    Pdbad=bytes([Pd[0],Pd[1],Pd[2],Pd[3],Pd[4],Pdbad[5]^1,Pd[6],Pd[7]])
for att in range(100):
    # exact prefix boundary with a 5-byte match: skipping it is not recoverable at ip+1
    b3=make_block(40, {5:Pdbad}, 213+att)
    if b3[13]!=d2[8] and b3[5:10]==Pd[:5]: break
else: raise RuntimeError('exact')
add_seq('dict-exact-prefix', [
    (b'', d1, len(d1)-1, 1),
    (d1, d2, len(d2)+32, 1),
    (d2, b3, len(b3)+32, 1),
])

# 5. stale entry below prefix: main loop
S=choose_markers(1, 2201)[0]
d1=make_block(128, {8:S}, 221)
d2=make_block(128, {}, 222, forbid_hashes=[h8(S)])
b3=make_block(40, {5:S}, 223)
add_seq('dict-stale-main', [
    (b'', d1, len(d1)-1, 1),
    (d1, d2, len(d2)+32, 1),
    (d2, b3, len(b3)+32, 1),
])

# 6. stale entry in next_match
P=choose_markers(1, 2301)[0]
d1=make_block(128, {8:S}, 231, forbid_hashes=[h8(P)])
d2=make_block(128, {16:P}, 232, forbid_hashes=[h8(S)])
for att in range(100):
    b3=make_block(40, {5:P, 13:S}, 233+att)
    if d2[24]!=S[0] and b3[21]!=0x55:
        break
else: raise RuntimeError('stale-next')
add_seq('dict-stale-next', [
    (b'', d1, len(d1)-1, 1),
    (d1, d2, len(d2)+32, 1),
    (d2, b3, len(b3)+32, 1),
])

# 7. ds > start
A=choose_markers(1, 2401)[0]
b1=make_block(32, {5:A}, 241)
D=make_block(100, {73:A}, 242)
b2=make_block(40, {5:A}, 243)
add_seq('dict-ds-gt-start', [
    (b'', b1, len(b1)+32, 1),
    (D, b2, len(b2)+32, 1),
])

# 8. ds == BLOCK_SIZE with start > ds
Abig=choose_markers(1, 2501)[0]
pmark=65500
b1=make_block(65536, {pmark:Abig}, 251, check_after_only=True)
b2=bytes([1,2,3,4])
start_after=len(b1)+len(b2)
doff=pmark-(start_after-65536)
D=bytearray(65536); D[doff:doff+8]=Abig; D=bytes(D)
for att in range(100):
    b3=make_block(40, {5:Abig}, 253+att)
    if b3[13]!=D[doff+8]: break
else: raise RuntimeError('bigdict')
add_seq('dict-65536', [
    (b'', b1, len(b1)-1, 1),
    (b'', b2, len(b2)-1, 1),
    (D, b3, len(b3)+32, 1),
])

# 9. distance exactly 65535
for att in range(10000):
    A=choose_markers(1, 2601+att)[0]
    hA=h8(A); hz=h8(b'\0'*8)
    if hA==hz: continue
    pref=bytearray(16); pref[0]=0; pref[1:9]=A
    ok=all(h8(bytes(pref[pos:pos+8]))!=hA for pos in range(2,13))
    if ok: break
else: raise RuntimeError('distance marker')
b1=bytearray(65534); b1[0]=0; b1[1:9]=A; b1=bytes(b1)
for att in range(100):
    pre=Rng(2700+att).bytes(2)
    b2=bytearray(pre + A + Rng(2701+att).bytes(30))
    if any(h8(bytes(b2[p:p+8]))==h8(A) for p in range(0,2)): continue
    break
else: raise RuntimeError('distance b2')
b2=bytes(b2)
add_seq('distance-65535', [
    (b'', b1, len(b1)-1, 1),
    (b1, b2, len(b2)+32, 1),
])

# 10. budget sweeps
def make_long_lit(length, tail_len):
    for seed in range(1000, 100000):
        lit=Rng(seed).bytes(length)
        if not no_dup4(lit): continue
        B=lit[:8]; hB=h8(B)
        if any(h8(lit[p:p+8])==hB for p in range(1,len(lit)-7)): continue
        tail=Rng(seed+50).bytes(tail_len)
        if tail[0]==lit[8]: continue
        src=lit+B+tail
        if any(h8(src[p:p+8])==hB for p in range(1,len(src)-7) if p!=length): continue
        return src
    raise RuntimeError('long lit')
# Reachable match positions under the increasing-step search: 498 is reached
# with step 4 (tail 7) and 498 mod 255 = 243; 2306 is reached with step 9
# (tail 12), 2306/255 = 9 and 2306 mod 255 = 11.
add_sweep('cap-literal-498', make_long_lit(498, 7))
add_sweep('cap-literal-2306', make_long_lit(2306, 12))

# Five literals, an 8-byte match, five final literals: the literal budget
# check's value equals the final output length exactly.
for seed in range(4242, 5000):
    P5=Rng(seed).bytes(5)
    h5=h8(P5+b'\0\0\0')
    if any(h8((P5+bytes([P5[0],P5[1],P5[2],P5[3],P5[4],P5[0],P5[1],P5[2]])+Rng(seed+1).bytes(5))[p:p+8])==h5 for p in range(1,4)):
        continue
    src=P5+bytes([P5[0],P5[1],P5[2],P5[3],P5[4],P5[0],P5[1],P5[2]])+Rng(seed+1).bytes(5)
    break
add_sweep('cap-literal-equality', src)
add_sweep('cap-long-match', bytes([0x41])*400)
for s in range(3000,7000):
    src=Rng(s).bytes(240)
    if no_dup4(src): break
add_sweep('cap-last-literals', src)

# 11. prefix mode cases
P,Q=choose_markers(2, 2801)
d1=make_block(256, {}, 281, forbid_hashes=[h8(P),h8(Q)])
d2=make_block(256, {16:P, 48:Q}, 282)
for att in range(100):
    b3=make_block(64, {5:P, 13:Q}, 283+att)
    if b3[13]!=d2[24] and b3[21]!=d2[56]: break
else: raise RuntimeError('prefix valid')
add_seq('prefix-valid-next', [
    (b'', d1, len(d1)-1, 1),
    (d1, d2, len(d2)+32, 1),
    (d2, b3, len(b3)+32, 1),
], mode=1)

P=choose_markers(1, 2901)[0]
d1=make_block(300, {}, 291, forbid_hashes=[h8(P)])
d2=make_block(300, {7:P}, 292)
for att in range(100):
    b3=make_block(64, {5:P}, 293+att)
    if b3[13]!=d2[15]: break
else: raise RuntimeError('prefix small')
add_seq('prefix-dict-small', [
    (b'', d1, len(d1)-1, 1),
    (d1, d2, len(d2)+32, 1),
    (d2, b3, len(b3)+32, 1),
], mode=1)

# write request
req=bytearray(b'LZ4RQ01\0')
req += struct.pack('<I', len(records))
for rec in records:
    if rec[0]=='seq':
        _,name,blocks=rec
        nb=name.encode()
        req += struct.pack('<BI',0,len(nb))+nb
        req += struct.pack('<I',len(blocks))
        for d,s,c,a,m in blocks:
            req += struct.pack('<I',len(d))+d
            req += struct.pack('<I',len(s))+s
            req += struct.pack('<IIB',c,a,m)
    else:
        _,name,d,s,a,lo,hi=rec
        nb=name.encode()
        req += struct.pack('<BI',1,len(nb))+nb
        req += struct.pack('<I',len(d))+d
        req += struct.pack('<I',len(s))+s
        req += struct.pack('<III',a,lo,hi)

if __name__ == '__main__':
    import os, tempfile
    if len(sys.argv) != 3:
        raise SystemExit('usage: lz4blockfixtures.py <lz4blocks> <output.bin>')
    oracle, output = sys.argv[1], sys.argv[2]
    with tempfile.TemporaryDirectory() as td:
        req_path = os.path.join(td, 'req.bin')
        out_path = os.path.join(td, 'pack.bin')
        open(req_path, 'wb').write(req)
        subprocess.run([oracle, req_path, out_path], check=True)
        os.makedirs(os.path.dirname(os.path.abspath(output)), exist_ok=True)
        with open(out_path, 'rb') as src, open(output, 'wb') as dst:
            dst.write(src.read())
    print('records', len(records), 'bytes', os.path.getsize(output))
