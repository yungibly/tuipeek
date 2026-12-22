"""Logs mouse events, to check that input looks like a real mouse."""
import re, sys, termios, tty

old = termios.tcgetattr(0)
tty.setraw(0)
sys.stdout.write("\x1b[?1002h\x1b[?1006h\x1b[2J\x1b[Hcard A        slot B\r\n")
sys.stdout.flush()
moves, buf = [], ""
while True:
    buf += sys.stdin.read(1)
    m = re.search(r"\x1b\[<(\d+);(\d+);(\d+)([Mm])", buf)
    if buf.endswith("q"):
        break
    if m:
        buf, code = "", int(m[1])
        if code == 32:
            moves.append(int(m[2]))
        state = "up" if m[4] == "m" else "down"
        sys.stdout.write(f"\x1b[3;1Hbutton {state} moves {len(moves)} at {m[2]}   ")
        sys.stdout.flush()
sys.stdout.write("\x1b[?1002l\x1b[?1006l")
termios.tcsetattr(0, termios.TCSADRAIN, old)
