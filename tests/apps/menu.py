"""A small curses menu. argv[1] renames an item, argv[2] is a crash key."""
import curses, sys, time

ITEMS = ["Install packages", "Configure network", "Set hostname", "Quit"]
if len(sys.argv) > 1 and sys.argv[1]:
    ITEMS[1] = open(sys.argv[1]).read().strip()


def main(s):
    curses.curs_set(0)
    curses.mousemask(curses.ALL_MOUSE_EVENTS)
    curses.mouseinterval(0)
    pick, note = 0, ""
    while True:
        s.erase()
        h, w = s.getmaxyx()
        if w < 30:
            raise RuntimeError("too narrow")
        s.box()
        s.addstr(0, 2, " Setup ")
        for n, item in enumerate(ITEMS):
            s.addstr(2 + n, 4, item, curses.A_REVERSE if n == pick else 0)
        s.addstr(7, 4, note)
        s.refresh()
        k = s.getch()
        if k == curses.KEY_DOWN:
            pick = (pick + 1) % len(ITEMS)
        elif k == curses.KEY_UP:
            pick = (pick - 1) % len(ITEMS)
        elif k == curses.KEY_MOUSE:
            _, x, y, _, _ = curses.getmouse()
            if 0 <= y - 2 < len(ITEMS):
                pick = y - 2
        elif k == 10:
            if ITEMS[pick] == "Quit":
                return
            s.addstr(7, 4, "Working...")
            s.refresh()
            time.sleep(0.5)
            note = "Done: " + ITEMS[pick]
        elif k == ord("x"):
            raise ValueError("boom")


curses.wrapper(main)
