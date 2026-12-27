"""The button and its window."""

from pathlib import Path

import pcbnew
import wx

from . import router

HERE = Path(__file__).resolve().parent
TITLE = "Sigil autorouter"
STAGES = {
    "negotiation": "Finding a way for every connection",
    "salvage": "Making room for the last ones",
    "cleanup": "Removing vias and detours",
    "pushing": "Removing vias and detours",
}


def plural(n, word):
    return f"{n} {word}" if n == 1 else f"{n} {word}s"


class Window(wx.Dialog):
    """Before, during and after a route. Ends with wx.ID_OK if there is a result to apply."""

    def __init__(self, parent, board, to_route):
        super().__init__(parent, title=TITLE, style=wx.DEFAULT_DIALOG_STYLE)
        self.board = board
        self.to_route = to_route
        self.job = None

        self.headline = wx.StaticText(self, label=f"{plural(to_route, 'connection')} to route")
        self.headline.SetFont(self.headline.GetFont().Bold().Scaled(1.2))
        self.details = wx.StaticText(self, label="Tracks and vias that are on the board stay as they are.")
        self.bar = wx.Gauge(self, range=max(1, to_route), size=self.FromDIP(wx.Size(380, -1)))
        self.bar.Hide()
        self.limit_label = wx.StaticText(self, label="Stop after")
        self.limit = wx.SpinCtrl(self, min=1, max=240, initial=2)
        self.limit_unit = wx.StaticText(self, label="minutes, or earlier if nothing is left to improve")
        limit = wx.BoxSizer(wx.HORIZONTAL)
        for item in (self.limit_label, self.limit, self.limit_unit):
            limit.Add(item, 0, wx.ALIGN_CENTER_VERTICAL | wx.RIGHT, self.FromDIP(6))

        self.close = wx.Button(self, wx.ID_CANCEL, "Cancel")
        self.go = wx.Button(self, wx.ID_ANY, "Route")
        self.go.SetDefault()
        buttons = wx.BoxSizer(wx.HORIZONTAL)
        buttons.AddStretchSpacer()
        buttons.Add(self.close, 0, wx.RIGHT, self.FromDIP(8))
        buttons.Add(self.go)

        column = wx.BoxSizer(wx.VERTICAL)
        for item in (self.headline, self.details, self.bar, limit):
            column.Add(item, 0, wx.EXPAND | wx.BOTTOM, self.FromDIP(12))
        column.SetMinSize(self.FromDIP(wx.Size(420, -1)))
        column.Add(buttons, 0, wx.EXPAND)
        frame = wx.BoxSizer()
        frame.Add(column, 1, wx.EXPAND | wx.ALL, self.FromDIP(18))
        self.SetSizerAndFit(frame)
        self.CentreOnParent()

        self.timer = wx.Timer(self)
        self.Bind(wx.EVT_TIMER, self.on_tick, self.timer)
        self.Bind(wx.EVT_BUTTON, self.on_go, self.go)
        self.Bind(wx.EVT_BUTTON, self.on_cancel, self.close)
        self.Bind(wx.EVT_CLOSE, self.on_cancel)

    def say(self, headline, details):
        self.headline.SetLabel(headline)
        self.details.SetLabel(details)

    def on_go(self, _event):
        if self.job:
            self.go.Disable()
            self.go.SetLabel("Finishing…")
            self.job.stop()
            return
        try:
            with wx.BusyCursor():
                self.job = router.Job(self.board, self.limit.GetValue() * 60)
        except router.RouterError as e:
            self.fail(str(e))
            return
        for item in (self.limit_label, self.limit, self.limit_unit):
            item.Hide()
        self.bar.Show()
        self.say("Routing…", "Reading the board")
        self.go.SetLabel("Stop and keep")
        self.GetSizer().Fit(self)
        self.timer.Start(100)

    def on_tick(self, _event):
        self.job.poll()
        if self.job.finished:
            self.timer.Stop()
            if self.job.error:
                self.fail(self.job.error)
            else:
                self.EndModal(wx.ID_OK)
            return
        p = self.job.progress
        if p:
            left = min(p["open"], self.to_route)
            self.bar.SetValue(self.to_route - left)
            self.say(STAGES.get(p["stage"], "Routing…"), f"{plural(left, 'connection')} open, {plural(p['vias'], 'via')}")

    def on_cancel(self, _event):
        self.timer.Stop()
        if self.job:
            self.job.cancel()
        self.EndModal(wx.ID_CANCEL)

    def fail(self, why):
        wx.MessageBox(f"The board was not changed.\n\n{why}", TITLE, wx.OK | wx.ICON_ERROR, self)
        self.EndModal(wx.ID_CANCEL)


class SigilPlugin(pcbnew.ActionPlugin):
    def defaults(self):
        self.name = "Route with Sigil"
        self.category = "Routing"
        self.description = "Route all open connections of the board"
        self.show_toolbar_button = True
        self.icon_file_name = str(HERE / "icon.png")
        self.dark_icon_file_name = str(HERE / "icon_dark.png")

    def Run(self):
        board = pcbnew.GetBoard()
        parent = next((w for w in wx.GetTopLevelWindows() if w.GetName() == "PcbFrame"), None)
        try:
            to_route = router.open_connections(board)
            if not to_route:
                wx.MessageBox("Every connection of this board is routed.", TITLE, wx.OK | wx.ICON_INFORMATION, parent)
                return
            router.check_outline(board)
            window = Window(parent, board, to_route)
            try:
                if window.ShowModal() != wx.ID_OK:
                    return
                result = window.job.result
            finally:
                window.Destroy()
            with wx.BusyCursor():
                tracks, vias = router.apply(board, result)
                left = router.open_connections(board)
            pcbnew.Refresh()
        except router.RouterError as e:
            wx.MessageBox(str(e), TITLE, wx.OK | wx.ICON_ERROR, parent)
            return
        if left:
            text = f"{to_route - left} of {plural(to_route, 'connection')} routed, {left} still open."
            if result["stopped"]:
                text += " With more time Sigil may find a way for them."
        else:
            text = f"{'The connection is' if to_route == 1 else f'All {to_route} connections are'} routed."
        text += f"\n\n{plural(tracks, 'track')} and {plural(vias, 'via')} were added. Undo takes them back."
        text += "\nRun the design rules checker before you order the board."
        wx.MessageBox(text, TITLE, wx.OK | wx.ICON_INFORMATION, parent)
