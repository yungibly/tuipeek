"""Small apps that misbehave in one way each: odd.py MODE [ARG]."""
import os, sys, termios, time, tty

mode, arg = sys.argv[1], (sys.argv + [""])[2]
old = termios.tcgetattr(0)


def at(row, text):
    sys.stdout.write(f"\x1b[{row + 1};1H\x1b[K{text}")
    sys.stdout.flush()


def key():
    return os.read(0, 4096).decode()


tty.setraw(0)
sys.stdout.write("\x1b[2J")
if mode == "slow":  # shows each key only after ARG seconds
    at(0, "ready")
    while (k := key()) != "q":
        time.sleep(float(arg))
        at(1, f"got {k}")
elif mode == "loading":  # not ready for keys at first
    at(0, "Loading...")
    time.sleep(0.8)
    termios.tcflush(0, termios.TCIFLUSH)
    n = 0
    at(0, "Items")
    at(1, "item 0")
    while key() != "q":
        n += 1
        at(1, f"item {n}")
elif mode == "job":  # leaves the old result up for a while
    at(0, "ready")
    n = 0
    while key() != "q":
        n += 1
        time.sleep(0.4)
        at(1, "Running")
        time.sleep(0.4)
        at(1, f"Done: run {n}")
elif mode == "ponders":  # works for a while in the middle of a repaint
    at(0, "ready")
    key()
    at(1, "first half")
    until = time.time() + 0.3
    while time.time() < until:
        pass
    at(2, "second half")
    key()
elif mode == "glitch":  # the box is wrong only while the first key is handled
    for row, edge in enumerate(["┌──────┐", "│ item │", "└──────┘"]):
        at(row, edge)
    key()
    at(1, "│ item   │")
    key()
    at(1, "│ item │  ")
    key()
elif mode == "fades":  # clears the screen well before it ends
    at(0, "ready")
    key()
    sys.stdout.write("\x1b[2J")
    sys.stdout.flush()
    time.sleep(0.65)
elif mode in ("reads", "oldmouse"):  # what arrives in one piece
    if mode == "oldmouse":
        sys.stdout.write("\x1b[?1000h")
    at(0, "ready")
    n, got = 0, []
    while True:
        got.append(key())
        at(1, " ".join(repr(g) for g in got))
elif mode == "deaf":  # never reads
    at(0, "ready")
    time.sleep(60)
elif mode == "copy":  # sets the clipboard with an empty selection, as tmux does
    at(0, "ready")
    key()
    sys.stdout.write("\x1b]52;;aGk=\x07")
    at(1, "copied")
    key()
elif mode == "size":
    at(0, f"COLUMNS={os.environ.get('COLUMNS')} NO_COLOR={os.environ.get('NO_COLOR')}")
    key()
elif mode == "messy":  # leaves the terminal raw
    at(0, "ready")
    sys.stdout.write("\x1b[>1u")
    key()
    sys.exit(0)
termios.tcsetattr(0, termios.TCSADRAIN, old)
