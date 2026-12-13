// Checks the pure-JS SHA-256 / HMAC-SHA256 used by src/viewer.html against published vectors.
// Run: node tests/hmac_vectors.mjs   (exits 1 on any failure)
//
// The block between the BEGIN/END markers is a verbatim copy of the block with the same
// markers in src/viewer.html. When one changes, copy it over the other.

// >>> BEGIN SHA-256 / HMAC-SHA256 — keep identical to the copy in tests/hmac_vectors.mjs >>>
const SHA_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2]);
// Uint8Array → Uint8Array(32).
function sha256(bytes) {
  const n = bytes.length;
  const padded = new Uint8Array(((n + 9 + 63) >> 6) << 6);
  padded.set(bytes);
  padded[n] = 0x80;
  const dv = new DataView(padded.buffer);
  dv.setUint32(padded.length - 8, Math.floor(n / 0x20000000)); // length in bits, high word
  dv.setUint32(padded.length - 4, (n << 3) >>> 0);             // and low word
  const h = new Uint32Array([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
  const w = new Uint32Array(64);
  for (let off = 0; off < padded.length; off += 64) {
    for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4);
    for (let i = 16; i < 64; i++) {
      const x = w[i - 15], y = w[i - 2];
      const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
      const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
      w[i] = w[i - 16] + s0 + w[i - 7] + s1; // a Uint32Array keeps the low 32 bits
    }
    let a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7];
    for (let i = 0; i < 64; i++) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const t1 = (hh + S1 + ch + SHA_K[i] + w[i]) | 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (S0 + maj) | 0;
      hh = g; g = f; f = e; e = (d + t1) | 0; d = c; c = b; b = a; a = (t1 + t2) | 0;
    }
    h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e; h[5] += f; h[6] += g; h[7] += hh;
  }
  const out = new Uint8Array(32);
  const odv = new DataView(out.buffer);
  for (let i = 0; i < 8; i++) odv.setUint32(i * 4, h[i]);
  return out;
}
// Uint8Array key, Uint8Array message → Uint8Array(32).
function hmacSha256(key, msg) {
  if (key.length > 64) key = sha256(key);
  const inner = new Uint8Array(64 + msg.length), outer = new Uint8Array(64 + 32);
  for (let i = 0; i < 64; i++) {
    const k = i < key.length ? key[i] : 0;
    inner[i] = k ^ 0x36;
    outer[i] = k ^ 0x5c;
  }
  inner.set(msg, 64);
  outer.set(sha256(inner), 64);
  return sha256(outer);
}
function toHex(bytes) {
  let s = "";
  for (let i = 0; i < bytes.length; i++) s += (bytes[i] < 16 ? "0" : "") + bytes[i].toString(16);
  return s;
}
function utf8Bytes(str) { return new TextEncoder().encode(str); }
function concatBytes(parts) {
  let n = 0;
  for (const p of parts) n += p.length;
  const out = new Uint8Array(n);
  let at = 0;
  for (const p of parts) { out.set(p, at); at += p.length; }
  return out;
}
// <<< END SHA-256 / HMAC-SHA256 <<<

const fromHex = s => Uint8Array.from(s.match(/../g) || [], h => parseInt(h, 16));
const filled = (n, b) => new Uint8Array(n).fill(b);

let failed = 0;
function check(name, got, want) {
  if (got === want) {
    console.log("ok   " + name);
  } else {
    failed++;
    console.error("FAIL " + name + "\n  got  " + got + "\n  want " + want);
  }
}

// SHA-256 (FIPS 180-4 examples).
check('sha256("")', toHex(sha256(new Uint8Array(0))),
  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
check('sha256("abc")', toHex(sha256(utf8Bytes("abc"))),
  "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
// Extra: a message that needs two blocks (an SDP always does).
check("sha256(two blocks)", toHex(sha256(utf8Bytes("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"))),
  "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");

// HMAC-SHA256 (RFC 4231).
check("RFC 4231 case 1", toHex(hmacSha256(filled(20, 0x0b), utf8Bytes("Hi There"))),
  "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
check("RFC 4231 case 2", toHex(hmacSha256(utf8Bytes("Jefe"), utf8Bytes("what do ya want for nothing?"))),
  "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
check("RFC 4231 case 4", toHex(hmacSha256(fromHex("0102030405060708090a0b0c0d0e0f10111213141516171819"), filled(50, 0xcd))),
  "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b");
// Extra: a key longer than one block is hashed first (RFC 4231 case 6).
check("RFC 4231 case 6", toHex(hmacSha256(filled(131, 0xaa), utf8Bytes("Test Using Larger Than Block-Size Key - Hash Key First"))),
  "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
// The page builds its message from parts: joined parts must equal the whole.
check("concatBytes", toHex(hmacSha256(utf8Bytes("Jefe"), concatBytes([utf8Bytes("what do ya want "), utf8Bytes("for nothing?")]))),
  "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");

if (failed) {
  console.error(failed + " check(s) failed");
  process.exit(1);
}
console.log("all checks passed");
