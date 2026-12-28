"""Runs `sigil` on a board and puts the copper it finds on the board. No windows here."""

import json
import os
import platform
import queue
import shutil
import subprocess
import tempfile
import threading
from pathlib import Path

import pcbnew

HERE = Path(__file__).resolve().parent


class RouterError(Exception):
    """Something the user has to know about, in words for them."""


def binary():
    """The `sigil` for this computer: from the package, or the one in SIGIL_BIN."""
    if os.environ.get("SIGIL_BIN"):
        return Path(os.environ["SIGIL_BIN"])
    system = {"Darwin": "macos", "Windows": "windows", "Linux": "linux"}.get(platform.system())
    machine = platform.machine().lower()
    machine = {"amd64": "x86_64", "aarch64": "arm64"}.get(machine, machine)
    path = HERE / "bin" / f"{system}-{machine}" / ("sigil.exe" if system == "windows" else "sigil")
    if not path.is_file():
        raise RouterError(f"There is no Sigil for this computer yet ({system}, {machine}).")
    if system != "windows" and not os.access(path, os.X_OK):
        path.chmod(0o755)  # KiCad does not keep that when it unpacks a plugin.
    return path


def open_connections(board):
    board.BuildConnectivity()
    connectivity = board.GetConnectivity()
    connectivity.RecalculateRatsnest()
    return connectivity.GetUnconnectedCount(False)


def selected_pads(board):
    """The pads of what is selected: pads, footprints, groups, and tracks and vias with the pads they lead to."""
    pads, copper = {}, []

    def add(item):
        if isinstance(item, pcbnew.FOOTPRINT):
            for pad in item.Pads():
                add(pad)
        elif isinstance(item, pcbnew.PAD):
            if item.GetNetCode() > 0 and item.IsOnCopperLayer():
                pads[item.m_Uuid.AsString()] = item
        elif isinstance(item, pcbnew.PCB_TRACK):  # Arcs and vias are tracks, too.
            copper.append(item)
        elif isinstance(item, pcbnew.PCB_GROUP):
            for member in item.GetItems():
                add(member.Cast())

    for footprint in board.GetFootprints():
        for item in [footprint] if footprint.IsSelected() else footprint.Pads():
            if item.IsSelected():
                add(item)
    for item in [*board.GetTracks(), *board.Groups()]:
        if item.IsSelected():
            add(item)

    connectivity = board.GetConnectivity()
    seen = set()
    while copper:
        track = copper.pop()
        key = track.m_Uuid.AsString()
        if key not in seen:
            seen.add(key)
            copper.extend(connectivity.GetConnectedTracks(track))
            for pad in connectivity.GetConnectedPads(track):
                add(pad)
    return list(pads.values())


def check_outline(board):
    """Without a closed outline nothing can say where the board ends."""
    try:
        closed = board.GetBoardPolygonOutlines(pcbnew.SHAPE_POLY_SET(), False)
    except TypeError:  # KiCad 8 and 9
        closed = board.GetBoardPolygonOutlines(pcbnew.SHAPE_POLY_SET())
    if not closed:
        raise RouterError(
            "The outline of the board on Edge.Cuts is missing or not closed. "
            "The design rules checker shows where."
        )


class Job:
    """One route. `poll` is to be called now and then, until `finished`."""

    def __init__(self, board, seconds, pads=None):
        """`pads`: route only the open connections that end there."""
        self.selection = pads is not None
        self.progress = None
        self.result = None
        self.error = None
        self.finished = False
        self._lines = queue.Queue()
        self._dir = Path(tempfile.mkdtemp(prefix="sigil-"))
        try:
            command = [str(binary()), "route", *self._export(board), "--remote"]
            if pads is not None:
                command += ["--pads", str(self._write_pads(pads))]
            command += ["--time-limit", str(seconds), "--threads", str(max(1, (os.cpu_count() or 2) - 1))]
            self._log = open(self._dir / "sigil.log", "w+", encoding="utf-8", errors="replace")
            self._process = subprocess.Popen(
                command,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=self._log,
                encoding="utf-8",
                # No console window on Windows.
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
        except OSError as e:
            self._clean_up()
            raise RouterError(f"Sigil does not start: {e}") from e
        except RouterError:
            self._clean_up()
            raise
        threading.Thread(target=self._read, daemon=True).start()

    def _export(self, board):
        """Write the board as it is on the screen to files; returns the arguments that name them."""
        copy = self._dir / "board.kicad_pcb"
        if not pcbnew.SaveBoard(str(copy), board, True):
            raise RouterError("KiCad could not write a copy of the board.")
        project = Path(board.GetFileName()).with_suffix(".kicad_pro")
        if board.GetFileName() and project.is_file():
            shutil.copy(project, copy.with_suffix(".kicad_pro"))
        return [str(copy), "-o", str(self._dir / "routed.kicad_pcb")]

    def _write_pads(self, pads):
        path = self._dir / "pads.json"
        listed = [
            {
                "name": f"{pad.GetParentFootprint().GetReference()}-{pad.GetNumber()}",
                "net": pad.GetNetname(),
                "at": [pad.GetPosition().x, pad.GetPosition().y],
            }
            for pad in pads
        ]
        path.write_text(json.dumps(listed), encoding="utf-8")
        return path

    def _read(self):
        for line in self._process.stdout:
            self._lines.put(line)
        self._lines.put(None)

    def poll(self):
        while not self.finished:
            try:
                line = self._lines.get_nowait()
            except queue.Empty:
                return
            if line is None:
                self._end()
                return
            try:
                message = json.loads(line)
            except ValueError:
                continue
            self.progress = message.get("progress", self.progress)
            self.result = message.get("result", self.result)

    def stop(self):
        """End the route early; what is routed by then is the result."""
        try:
            self._process.stdin.write("stop\n")
            self._process.stdin.flush()
        except (OSError, ValueError):
            pass  # It has ended by itself.

    def cancel(self):
        """End it without a result."""
        if self.finished:
            return
        self.finished = True
        self._process.kill()
        self._process.wait()
        self._clean_up()

    def _end(self):
        code = self._process.wait()
        self.finished = True
        if self.result is None:
            self._log.seek(0)
            lines = [line.strip() for line in self._log if line.strip()]
            errors = [line for line in lines if line.startswith(("Error", "thread"))]
            self.error = (errors or lines or [f"It ended with code {code}."])[-1]
        self._clean_up()

    def _clean_up(self):
        log = getattr(self, "_log", None)
        if log:
            log.close()
        shutil.rmtree(self._dir, ignore_errors=True)


def fill_zones(board):
    zones = board.Zones()
    if len(zones):
        pcbnew.ZONE_FILLER(board).Fill(zones)


def apply(board, result):
    """Add the copper of `result` to `board` and fill its zones. Returns how many tracks and vias it is."""
    nets, layers = {}, {}

    def net(name):
        if name not in nets:
            nets[name] = board.FindNet(name)
        if nets[name] is None:
            raise RouterError(f"The board has no net {name}.")
        return nets[name]

    def layer(name):
        if name not in layers:
            layers[name] = board.GetLayerID(name)
        return layers[name]

    items = []
    for t in result["tracks"]:
        track = pcbnew.PCB_TRACK(board)
        track.SetStart(pcbnew.VECTOR2I(*t["start"]))
        track.SetEnd(pcbnew.VECTOR2I(*t["end"]))
        track.SetWidth(t["width"])
        track.SetLayer(layer(t["layer"]))
        track.SetNet(net(t["net"]))
        items.append(track)
    outer = {pcbnew.F_Cu, pcbnew.B_Cu}
    for v in result["vias"]:
        via = pcbnew.PCB_VIA(board)
        via.SetPosition(pcbnew.VECTOR2I(*v["at"]))
        via.SetWidth(v["diameter"])
        via.SetDrill(v["drill"])
        span = layer(v["from"]), layer(v["to"])
        if set(span) != outer:
            via.SetViaType(pcbnew.VIATYPE_BLIND_BURIED if hasattr(pcbnew, "VIATYPE_BLIND_BURIED") else pcbnew.VIATYPE_BLIND)
        via.SetLayerPair(*span)
        via.SetNet(net(v["net"]))
        items.append(via)
    # Only when all of them are there: all or nothing.
    for item in items:
        board.Add(item)
    if items:
        fill_zones(board)
    return len(result["tracks"]), len(result["vias"])
