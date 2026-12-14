#!/usr/bin/env python3
"""pty-record — a bridge that records what a child and its terminal say to each other.

Run it inside a terminal, wrapping the child:

    tools/pty-record.py [-o /tmp/flow.bin] -- pi        # bridge + record + report
    tools/pty-record.py replay /tmp/flow.bin            # child's bytes again, raw

Every byte is relayed untouched. The record is one frame per read:
`dir(1) ms(8 LE) len(4 LE) payload` — dir 1 is child→terminal, 2 terminal→child.
Interesting escapes are reported on stdout as they happen: kitty
transmissions (reassembled across `m=` chunks), sixel, OSC 8/52/1337, the
modes the child sets, and the terminal's answers — which is where a producer
and a terminal disagree.
"""
import fcntl, os, pty, select, signal, struct, sys, termios, time, tty

MAGIC = b"PTVR1"
OUT, IN = 1, 2

MOUSE = {"?1000": "mouse click", "?1002": "mouse drag", "?1003": "all motion",
         "?1004": "focus", "?1006": "SGR mouse", "?1016": "SGR-px mouse",
         "?1049": "alt screen", "?2004": "bracketed paste",
         "?2026": "sync output", "?1": "app cursor keys", "?25": "cursor"}


def pack(dirn, ms, data):
    return bytes((dirn,)) + struct.pack("<QI", ms, len(data)) + data


def load(path):
    buf = open(path, "rb").read()
    if not buf.startswith(MAGIC):
        sys.exit(f"pty-record: {path}: not a pty-record file")
    frames, off = [], 5
    while off + 13 <= len(buf):
        dirn = buf[off]
        ms, ln = struct.unpack_from("<QI", buf, off + 1)
        frames.append((dirn, ms, buf[off + 13:off + 13 + ln]))
        off += 13 + ln
    return frames


def kv(params):
    out = {}
    for tok in params.split(b","):
        k, _, v = tok.partition(b"=")
        if k:
            out[k.decode("latin1")] = v.decode("latin1")
    return out


def scan(buf):
    """Yield (start, end, kind, body) for every escape in buf."""
    i, n = 0, len(buf)
    while i < n - 1:
        if buf[i] != 0x1B:
            i += 1
            continue
        c = buf[i + 1]
        if c == 0x5B:  # CSI
            j = i + 2
            while j < n and not (0x40 <= buf[j] <= 0x7E):
                j += 1
            if j >= n:
                break
            yield i, j + 1, "csi", bytes(buf[i + 2:j + 1])
            i = j + 1
        elif c in (0x5D, 0x5F, 0x50, 0x5E):  # OSC APC DCS PM
            kind = {0x5D: "osc", 0x5F: "apc", 0x50: "dcs", 0x5E: "pm"}[c]
            j, term = i + 2, 0
            while j < n:
                if buf[j] == 0x07:
                    term = 1
                    break
                if buf[j] == 0x1B and j + 1 < n and buf[j + 1] == 0x5C:
                    term = 2
                    break
                j += 1
            if not term:
                break
            yield i, j + term, kind, bytes(buf[i + 2:j])
            i = j + term
        else:
            yield i, i + 2, "esc", bytes(buf[i + 1:i + 2])
            i += 2


def report(dirn, ms, frames):
    """Print the interesting escapes of one direction's stream."""
    buf, bounds, total = b"", [], 0
    for _, f_ms, payload in frames:
        if _ == dirn:
            bounds.append((total, f_ms))
            buf += payload
            total += len(payload)
    imgs, other, auto, open_key = {}, 0, 0, None
    for start, end, kind, body in scan(buf):
        ms = next((b[1] for b in bounds if b[0] >= start), bounds[-1][1] if bounds else 0)
        if kind == "apc":
            if body[:1] == b"G":  # kitty: the G is the command, not a key
                body = body[1:]
            params, _, payload = body.partition(b";")
            k = kv(params)
            if payload:
                # only the first chunk of a transmission carries i=; the m=1/m=0
                # continuations come without an id and belong to the open one
                if k.get("i"):
                    key = k["i"]
                elif open_key is not None:
                    key = open_key
                else:
                    auto += 1
                    key = f"auto#{auto}"
                img = imgs.setdefault(key, {"k": k, "b": 0, "n": 0, "t": ms})
                img["b"] += len(payload)
                img["n"] += 1
                if k.get("m") == "1":
                    open_key = key
                else:
                    open_key = None
                    keys = " ".join(f"{x}={img['k'][x]}" for x in
                                    ("i", "a", "f", "c", "r", "C", "q") if x in img["k"])
                    warn = " (no m=0!)" if "m" not in k and img["n"] > 1 else ""
                    print(f"  {ms/1000:7.3f}  kitty {keys} — chunks {img['n']}, "
                          f"{img['b']:,} B payload ≈ {img['b']*3//4:,} B raw{warn}")
                    del imgs[key]
            elif k.get("a") == "p":
                print(f"  {ms/1000:7.3f}  kitty placement i={k.get('i')} p={k.get('p')}")
            elif k.get("a") == "q":
                print(f"  {ms/1000:7.3f}  kitty probe a=q")
            elif k.get("a") == "d":
                print(f"  {ms/1000:7.3f}  kitty delete d={k.get('d')} i={k.get('i')}")
            elif body[:2] == b"i=":
                print(f"  {ms/1000:7.3f}  kitty reply: {body[:60].decode('latin1')}")
        elif kind == "dcs":
            if b"q" in body.split(b";")[-1][:4] or body[:1] in b"0123456789;":
                print(f"  {ms/1000:7.3f}  sixel stream, {len(body):,} B")
            elif body.startswith(b"+"):
                print(f"  {ms/1000:7.3f}  XTGETTCAP: {body[:40].decode('latin1')}")
            else:
                other += 1
        elif kind == "osc":
            num, _, rest = body.partition(b";")
            if num == b"8":
                print(f"  {ms/1000:7.3f}  OSC 8 link: {rest.decode('latin1', 'replace')[:80]}")
            elif num == b"52":
                print(f"  {ms/1000:7.3f}  OSC 52 clipboard, {len(rest):,} B")
            elif num == b"1337":
                print(f"  {ms/1000:7.3f}  iterm2 image, {len(body):,} B")
            elif num in (b"4", b"10", b"11"):
                print(f"  {ms/1000:7.3f}  OSC {num.decode()} colour query/set")
            else:
                other += 1
        elif kind == "csi":
            s = body.decode("latin1")
            final, p = s[-1], s[:-1]
            if final in "hl" and p.startswith("?"):
                modes = [f"?{m} {'on' if final == 'h' else 'off'}"
                         f" ({MOUSE.get('?' + m)})"
                         for m in p[1:].split(";")]
                print(f"  {ms/1000:7.3f}  DECSET: {', '.join(modes)}")
            elif final == "c":
                print(f"  {ms/1000:7.3f}  DA query: ESC[{p}c")
            elif final == "t" and p.split(";")[0] in ("14", "16", "18"):
                print(f"  {ms/1000:7.3f}  size query CSI {p}t")
            elif final == "t" and p.split(";")[0] in ("4", "6", "8"):
                print(f"  {ms/1000:7.3f}  size reply ESC[{p}t")
            elif final == "R":
                print(f"  {ms/1000:7.3f}  cursor report ESC[{p}R")
            else:
                other += 1
    if other:
        print(f"  (+{other} smaller escapes not shown)")
    if imgs:
        for key, img in imgs.items():
            print(f"  (incomplete transmission i={key}: {img['n']} chunks, {img['b']:,} B)")


def record(cmd, path):
    pid, master = pty.fork()
    if pid == 0:
        try:
            os.execvp(cmd[0], cmd)
        except OSError as e:
            sys.stderr.write(f"pty-record: {e}\n")
            os._exit(127)
    tty_fd = sys.stdin.fileno() if sys.stdin.isatty() else None
    old = None
    if tty_fd is not None:
        old = termios.tcgetattr(tty_fd)
        tty.setraw(tty_fd)
        try:
            fcntl.ioctl(master, termios.TIOCSWINSZ,
                        fcntl.ioctl(tty_fd, termios.TIOCGWINSZ, b"\0" * 8))
        except OSError:
            pass
    winch = [False]
    signal.signal(signal.SIGWINCH, lambda *_: winch.__setitem__(0, True))

    def reap():
        _, status = os.waitpid(pid, 0)
        return os.waitstatus_to_exitcode(status)

    frames = {OUT: [], IN: []}
    code, start = None, time.monotonic()
    try:
        with open(path, "wb") as rec:
            rec.write(MAGIC)
            fds = [fd for fd in (tty_fd, master) if fd is not None]
            while fds:
                try:
                    r, _, _ = select.select(fds, [], [], 0.5)
                except InterruptedError:
                    continue
                if winch[0]:
                    winch[0] = False
                    try:
                        fcntl.ioctl(master, termios.TIOCSWINSZ,
                                    fcntl.ioctl(tty_fd, termios.TIOCGWINSZ, b"\0" * 8))
                    except OSError:
                        pass
                for fd in r:
                    try:
                        data = os.read(fd, 1 << 16)
                    except OSError:  # EIO: the child's pty is gone
                        data = b""
                    dirn = OUT if fd == master else IN
                    ms = int((time.monotonic() - start) * 1000)
                    frames[dirn].append((dirn, ms, data))
                    if not data:
                        code = reap() if fd == master else (os.kill(pid, 15), reap())[1]
                        fds = []
                        break
                    rec.write(pack(dirn, ms, data))
                    try:
                        os.write(tty_fd if dirn == OUT else master, data)
                    except OSError:
                        code = reap()
                        fds = []
                        break
    finally:
        if old is not None:
            termios.tcsetattr(tty_fd, termios.TCSANOW, old)
        if code is None:
            try:
                os.kill(pid, 15)
                code = reap()
            except OSError:
                pass
    print(f"pty-record: child exit {code}, {len(frames[OUT])}+{len(frames[IN])} frames "
          f"({len(open(path,'rb').read()):,} B) → {path}", file=sys.stderr)
    print("child → terminal:")
    report(OUT, 0, frames[OUT])
    print("terminal → child:")
    report(IN, 0, frames[IN])
    sys.exit(abs(code or 0))


def replay(path, dirn):
    buf = b"".join(p for d, _, p in load(path) if d == dirn)
    sys.stdout.buffer.write(buf)
    sys.stdout.buffer.flush()


def main(argv):
    if not argv or argv[0] in ("-h", "--help"):
        print(__doc__)
        return
    if argv[0] == "replay":
        d = IN if len(argv) > 2 and argv[1] == "--in" else OUT
        return replay(argv[-1], d)
    path, cmd = "/tmp/pty-record-%d.bin" % os.getpid(), list(argv)
    if cmd[0] == "-o":
        path, cmd = cmd[1], cmd[2:]
    if cmd and cmd[0] == "--":
        cmd = cmd[1:]
    if not cmd:
        print(__doc__)
        return 2
    record(cmd, path)


if __name__ == "__main__":
    main(sys.argv[1:])
