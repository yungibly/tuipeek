#!/usr/bin/env python3
"""Works like a chat: finished cards go into the normal scrollback for good, and
only the prompt box at the bottom is redrawn. Enter adds a card.
With "broken", the prompt box is one column too narrow at the bottom border."""
import os, signal, sys, termios, tty

broken = "broken" in sys.argv
drawn = 0
cards = 0


def box(title, lines, bad=False):
    w = os.get_terminal_size().columns
    out = ["╭─ " + title + " " + "─" * (w - 5 - len(title)) + "╮"]
    out += ["│ " + line[: w - 4].ljust(w - 4) + " │" for line in lines]
    return out + ["╰" + "─" * (w - (3 if bad else 2)) + "╯"]


def live(erase=True):
    global drawn
    up = f"\x1b[{drawn - 1}A" if erase and drawn > 1 else ""
    lines = box("prompt", ["> type here"], broken) + [f" {cards} cards"]
    sys.stdout.write((up + "\r\x1b[J" if erase else "") + "\r\n".join(lines))
    sys.stdout.flush()
    drawn = len(lines)


def card():
    global cards, drawn
    cards += 1
    sys.stdout.write((f"\x1b[{drawn - 1}A" if drawn > 1 else "") + "\r\x1b[J")
    sys.stdout.write("\r\n".join(box(f"card {cards}", [f"const answer = {cards};", "a second line"])) + "\r\n")
    live(erase=False)


old = termios.tcgetattr(0)
tty.setraw(0)
signal.signal(signal.SIGWINCH, lambda *_: live())
try:
    live()
    for _ in range(3):
        card()
    while True:
        try:
            key = os.read(0, 1)
        except InterruptedError:
            continue
        if key in (b"q", b""):
            break
        if key == b"\r":
            card()
finally:
    termios.tcsetattr(0, termios.TCSADRAIN, old)
    print()
