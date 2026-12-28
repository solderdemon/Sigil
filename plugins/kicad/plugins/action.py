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

    def __init__(self, parent, board, to_route, pads):
        super().__init__(parent, title=TITLE, style=wx.DEFAULT_DIALOG_STYLE)
        self.board = board
        self.to_route = to_route
        self.pads = pads
        self.job = None

        self.headline = wx.StaticText(self, label=plural(to_route, "open connection"))
        self.headline.SetFont(self.headline.GetFont().Bold().Scaled(1.2))
        self.details = wx.StaticText(self, label="Tracks and vias that are on the board stay as they are.")
        self.everything = wx.RadioButton(self, label="The whole board", style=wx.RB_GROUP)
        self.selection = wx.RadioButton(self, label=f"Only what ends at the {plural(len(pads), 'selected pad')}")
        self.selection.SetValue(bool(pads))
        self.everything.Show(bool(pads))
        self.selection.Show(bool(pads))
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
        for item in (self.headline, self.details, self.everything, self.selection, self.bar, limit):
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
                pads = self.pads if self.selection.GetValue() else None
                self.job = router.Job(self.board, self.limit.GetValue() * 60, pads)
        except router.RouterError as e:
            self.fail(str(e))
            return
        if pads:
            self.to_route = 0  # Sigil counts them.
        for item in (self.everything, self.selection, self.limit_label, self.limit, self.limit_unit):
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
            if self.job.selection and p["open"] > self.to_route:
                self.to_route = p["open"]
                self.bar.SetRange(self.to_route)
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
        self.description = "Route the open connections of the board, or of what is selected"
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
            window = Window(parent, board, to_route, router.selected_pads(board))
            try:
                if window.ShowModal() != wx.ID_OK:
                    return
                result = window.job.result
            finally:
                window.Destroy()
            selected = result.get("selected")
            if selected and not selected["connections"]:
                text = "Nothing is open at the selected pads. The board was not changed."
                wx.MessageBox(text, TITLE, wx.OK | wx.ICON_INFORMATION, parent)
                return
            with wx.BusyCursor():
                if selected:
                    # Up to date zones may join more than before. That must not hide what is cut.
                    router.fill_zones(board)
                    to_route = router.open_connections(board)
                tracks, vias = router.apply(board, result)
                left = router.open_connections(board)
            pcbnew.Refresh()
        except router.RouterError as e:
            wx.MessageBox(str(e), TITLE, wx.OK | wx.ICON_ERROR, parent)
            return
        cut = 0
        if selected:
            # What else is open now was joined by zones before.
            cut = left - to_route + selected["connections"] - selected["cut"] - selected["open"]
            to_route, left = selected["connections"], selected["open"]
        if left:
            text = f"{to_route - left} of {plural(to_route, 'connection')} routed, {left} still open."
            if result["stopped"]:
                text += " With more time Sigil may find a way for them."
        else:
            text = f"{'The connection is' if to_route == 1 else f'All {to_route} connections are'} routed."
        text += f"\n\n{plural(tracks, 'track')} and {plural(vias, 'via')} were added. Undo takes them back."
        if cut > 0:
            text += f"\n\nTracks cut through zones: {plural(cut, 'other connection')} that they made {'is' if cut == 1 else 'are'} open now. A route of the whole board can close them where there is room."
        text += "\nRun the design rules checker before you order the board."
        wx.MessageBox(text, TITLE, wx.OK | wx.ICON_INFORMATION, parent)
