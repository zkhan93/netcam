"""Encode a wall-clock timestamp into the pixels of a frame, and read it back.

The timestamp survives JPEG compression because each bit is a solid
black/white square aligned to JPEG's 8x8 blocks. 48 bits of microseconds
(wraps every ~8.9 years) plus a 16-bit check word = 64 squares in one row.
"""

BITS = 64
MASK48 = (1 << 48) - 1


def block_size(width):
    return max(8, (width // 80) // 8 * 8)  # 16 px at 1280 wide


def _check(v):
    return (v ^ (v >> 16) ^ (v >> 32) ^ 0x5A5A) & 0xFFFF


def encode(ts_us):
    v = ts_us & MASK48
    word = (v << 16) | _check(v)
    return [(word >> (BITS - 1 - i)) & 1 for i in range(BITS)]


def stamp_luma(y_plane, width, ts_us):
    """Draw the timestamp into a bytearray Y (luma) plane, row-major, stride=width."""
    b = block_size(width)
    white = b"\xeb" * b
    black = b"\x10" * b
    for i, bit in enumerate(encode(ts_us)):
        x = b + i * b
        pix = white if bit else black
        for row in range(b, 2 * b):
            off = row * width + x
            y_plane[off:off + b] = pix


def read_luma(gray, width, stride=None):
    """Return the timestamp (us, 48-bit) from a GRAY8 frame, or None if unreadable."""
    stride = stride or width
    b = block_size(width)
    cy = b + b // 2
    word = 0
    for i in range(BITS):
        cx = b + i * b + b // 2
        s = 0
        for dy in (-2, 0, 2):
            off = (cy + dy) * stride + cx
            s += gray[off - 2] + gray[off] + gray[off + 2]
        word = (word << 1) | (1 if s > 9 * 128 else 0)
    v = word >> 16
    if (word & 0xFFFF) != _check(v):
        return None
    return v


def age_us(stamp_us, now_us):
    return (now_us - stamp_us) & MASK48
