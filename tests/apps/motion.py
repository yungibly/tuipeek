"""An app in motion: a title is drawn letter by letter at the start, `s` slides
a block to the other side, `w` makes waves until the next key."""
import os, select, sys, termios, time, tty

W, H = os.get_terminal_size()
TITLE, BLOCK = "Motion", "\x1b[7m    \x1b[0m"


def at(row, text):
    return f"\x1b[{row + 1};1H\x1b[K{text}"


def show(*rows):
    sys.stdout.write("".join(rows))
    sys.stdout.flush()


def key(wait=None):
    return os.read(0, 1) if select.select([0], [], [], wait)[0] else b""


def tween(seconds, draw):
    """Calls draw with 0 to 1, by the clock, however slow the machine is."""
    start, part = time.time(), 0
    while part < 1:
        part = min((time.time() - start) / seconds, 1)
        draw(1 - (1 - part) ** 3)
        time.sleep(1 / 60)


old = termios.tcgetattr(0)
tty.setraw(0)
side = 0
show("\x1b[?1049h\x1b[?25l", at(4, "s slide  w wave"), at(2, BLOCK))
tween(0.6, lambda part: show(at(0, TITLE[: round(part * len(TITLE))])))
while (k := key()) != b"q":
    if k == b"s":
        start, side = side, W - 4 - side
        tween(0.5, lambda part: show(at(2, " " * round(start + (side - start) * part) + BLOCK)))
    elif k == b"w":
        while not key(1 / 60):
            shift = int(time.time() * 20)
            show(*(at(row, "".join(" ░▒▓█▓▒░"[(col + row * 2 - shift) % 8] for col in range(W))) for row in range(H)))
show("\x1b[?25h\x1b[?1049l")
termios.tcsetattr(0, termios.TCSADRAIN, old)
