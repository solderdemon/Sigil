"""Sigil in KiCad's PCB editor: a button that routes the board."""

try:
    from .action import SigilPlugin

    SigilPlugin().register()
except Exception:  # KiCad says nothing about a plugin that does not load.
    import logging

    logging.getLogger("sigil").exception("The Sigil plugin does not load")
