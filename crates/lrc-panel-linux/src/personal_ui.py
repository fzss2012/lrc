"""Native Linux account panel, embedded in lrc-panel-linux."""
import datetime
import json
import sys
import threading

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk, Pango


def send(action, **fields):
    print(json.dumps(dict(action=action, **fields)), flush=True)


def column(spacing=10):
    return Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=spacing)


def row(*children):
    box = Gtk.Box(spacing=10)
    for child in children:
        box.pack_start(child, False, False, 0)
    return box


def label(text=""):
    widget = Gtk.Label(label=text, xalign=0)
    widget.set_line_wrap(True)
    widget.set_max_width_chars(72)
    return widget


def heading(text):
    widget = label()
    widget.set_markup("<b>" + text + "</b>")
    return widget


def button(text, callback):
    widget = Gtk.Button.new_with_label(text)
    widget.connect("clicked", lambda _: callback())
    return widget


def timestamp(seconds):
    try:
        if seconds:
            return datetime.datetime.fromtimestamp(seconds).strftime("%Y-%m-%d %H:%M")
    except (OverflowError, ValueError, OSError):
        pass
    return "未知"


class Panel:
    def __init__(self):
        self.state = {}
        self.rows = None
        self.display_options = None
        self.window = Gtk.Window(title="远程控制服务")
        self.window.set_wmclass("lrc-panel", "LrcPanel")
        self.window.set_default_size(620, 560)
        self.window.set_border_width(20)
        self.window.connect("delete-event", self.hide)
        body = column(12)
        self.window.add(body)
        self.pages = Gtk.Stack()
        body.pack_start(self.pages, True, True, 0)

        login = column(10)
        self.pages.add_named(login, "login")
        self.account = Gtk.Entry()
        self.password = Gtk.Entry(visibility=False)
        self.password.set_input_purpose(Gtk.InputPurpose.PASSWORD)
        credentials = Gtk.Grid(row_spacing=10, column_spacing=10)
        for index, (title, entry) in enumerate([("账号", self.account), ("密码", self.password)]):
            caption = label(title)
            caption.set_mnemonic_widget(entry)
            caption.set_size_request(80, -1)
            entry.set_width_chars(32)
            credentials.attach(caption, 0, index, 1, 1)
            credentials.attach(entry, 1, index, 1, 1)
        login.add(credentials)
        login.add(label("登录后，这台电脑会加入我的电脑，并允许你从其他电脑连接。"))
        self.account.connect("activate", lambda _: self.password.grab_focus())
        self.password.connect("activate", lambda _: self.login())
        self.login_allow = Gtk.CheckButton.new_with_label("允许本机被控")
        login.add(self.login_allow)
        self.submit = button("登录", self.login)
        self.submit.get_style_context().add_class("suggested-action")
        login.add(row(self.submit))

        home = column()
        self.pages.add_named(home, "home")
        self.identity = heading("")
        self.identity.set_ellipsize(Pango.EllipsizeMode.END)
        self.host_state = label()
        local = column(4)
        local.add(self.identity)
        local.add(self.host_state)
        self.logout = button("退出账号", lambda: send("logout"))
        header = row()
        header.pack_start(local, True, True, 0)
        self.logout.set_valign(Gtk.Align.START)
        header.pack_end(self.logout, False, False, 0)
        home.add(header)
        self.name = Gtk.Entry(max_length=128, width_chars=28)
        self.name.connect("activate", lambda _: self.rename())
        self.rename_button = button("保存设备名", self.rename)
        home.add(row(self.name, self.rename_button))
        self.allow = Gtk.CheckButton.new_with_label("允许本机被控")
        self.allow.connect("toggled", self.toggle, "allow")
        self.end = button("结束当前会话", lambda: send("end_incoming"))
        home.add(row(self.allow, self.end))
        home.add(heading("我的其他电脑"))
        self.devices = Gtk.ListStore(str, str, str, bool)
        self.table = Gtk.TreeView(model=self.devices)
        for i, title in [(1, "设备名称"), (2, "状态")]:
            cell = Gtk.CellRendererText(ellipsize=Pango.EllipsizeMode.END)
            field = Gtk.TreeViewColumn(title, cell, text=i)
            field.set_expand(i == 1)
            if i == 2:
                field.set_min_width(250)
            self.table.append_column(field)
        self.table.get_selection().connect("changed", lambda _: self.connection_controls())
        self.table.connect("row-activated", lambda *_: self.connect_selected(cancel_if_running=False))
        scroller = Gtk.ScrolledWindow()
        scroller.set_min_content_height(90)
        scroller.add(self.table)
        home.pack_start(scroller, True, True, 0)
        self.freshness = label()
        home.add(self.freshness)
        self.connect_btn = button("连接", self.connect_selected)
        self.connect_btn.get_style_context().add_class("suggested-action")
        self.connection = label()
        self.connection.set_valign(Gtk.Align.CENTER)
        connect_row = row(self.connect_btn)
        connect_row.pack_start(self.connection, True, True, 0)
        home.add(connect_row)

        display_label = label("远程显示器")
        self.displays = Gtk.ComboBoxText()
        display_label.set_mnemonic_widget(self.displays)
        self.switch_display = button("切换", self.select_display)
        self.switch_display.set_sensitive(False)
        self.displays.connect("changed", lambda _: self.display_button_state())
        self.display_message = label()
        self.display_row = row(display_label, self.displays, self.switch_display)
        self.display_row.pack_start(self.display_message, True, True, 0)
        home.add(self.display_row)

        self.details = Gtk.Expander(label="连接详情")
        detail_box = column(6)
        self.ssh = Gtk.CheckButton.new_with_label("启用 SSH 隧道")
        self.ssh.connect("toggled", self.toggle, "ssh")
        self.routes = label()
        self.services = label()
        self.metrics = label()
        detail_box.add(self.routes)
        detail_box.add(self.services)
        detail_box.add(self.metrics)
        detail_box.add(row(self.ssh))
        self.details.add(detail_box)
        home.add(self.details)
        self.warning = label()
        self.error = label()
        body.add(self.warning)
        body.add(self.error)
        footer = row()
        footer.pack_end(button("退出程序", lambda: send("quit")), False, False, 0)
        body.add(footer)
        body.show_all()
        self.display_row.hide()

    def hide(self, *_):
        self.password.set_text("")
        self.window.hide()
        return True

    def login(self):
        if self.state.get("busy") or not self.submit.get_sensitive():
            return
        account = self.account.get_text()
        password = self.password.get_text()
        if not account.strip() or not password:
            self.error.set_text("请输入账号和密码")
            self.error.show()
            (self.password if account.strip() else self.account).grab_focus()
            return
        self.submit.set_sensitive(False)
        send("login", account=account, password=password, allow=self.login_allow.get_active())
        self.password.set_text("")

    def rename(self):
        if self.rename_button.get_sensitive():
            send("rename", name=self.name.get_text().strip())

    def toggle(self, button, key):
        on = button.get_active()
        if on != self.state[key] and not self.state["busy"]:
            send(key, on=on)

    def selected(self):
        model, item = self.table.get_selection().get_selected()
        return model[item] if item is not None else None

    def update_rows(self, devices):
        if devices == self.rows:
            return
        selected = self.selected()
        selected_id = selected[0] if selected is not None else None
        self.devices.clear()
        for device_id, name, state, seen in devices:
            status = f"离线 · 最后在线 {timestamp(seen)}" if state == "离线" else state
            item = self.devices.append([device_id, name, status, state == "可连接"])
            if device_id == selected_id or (selected_id is None and len(devices) == 1):
                self.table.get_selection().select_iter(item)
        self.rows = devices

    def connection_controls(self):
        if not self.state:
            return
        selected = self.selected()
        viewer = self.state["viewer"]
        active = viewer and viewer[0] != "finished"
        retry = viewer and selected is not None and viewer[2] == selected[0]
        if active:
            title = {"connected": "关闭远程画面", "connecting": "取消连接",
                     "reconnecting": "取消重连",
                     "cancelling": "正在断开"}[viewer[0]]
            enabled = viewer[0] != "cancelling"
        else:
            title = "重新连接" if retry else "连接"
            enabled = (selected is not None and selected[3] and self.state["fresh"]
                       and not self.state["busy"])
        self.connect_btn.set_label(title)
        self.connect_btn.set_sensitive(bool(enabled))
        self.connection.set_text(viewer[1] if active or retry else "")

    def connect_selected(self, cancel_if_running=True):
        if not self.connect_btn.get_sensitive():
            return
        viewer = self.state["viewer"]
        if viewer and viewer[0] != "finished":
            if cancel_if_running:
                send("cancel")
        elif self.selected() is not None:
            send("connect", id=self.selected()[0])

    def update_displays(self):
        viewer = self.state["viewer"]
        outputs = self.state["displays"]
        generation = self.state["display_generation"]
        available = viewer and viewer[0] == "connected" and generation is not None and len(outputs) > 1
        options = (viewer[2], generation, outputs) if available else None
        if options != self.display_options:
            self.displays.remove_all()
            if available:
                self.displays.append("", "选择显示器")
                for index, width, height in outputs:
                    self.displays.append(str(index), f"显示器 {index + 1} · {width}×{height}")
                self.displays.set_active(0)
            self.display_options = options
        self.display_row.set_visible(bool(available))
        self.displays.set_sensitive(bool(available and not self.state["busy"]))
        self.display_message.set_text(self.state["display_message"])
        self.display_button_state()

    def display_button_state(self):
        enabled = self.displays.get_sensitive() and bool(self.displays.get_active_id())
        self.switch_display.set_sensitive(enabled)

    def select_display(self):
        if self.switch_display.get_sensitive():
            send("select_display", target=self.state["viewer"][2],
                 generation=self.state["display_generation"],
                 index=int(self.displays.get_active_id()))

    def update(self, packet):
        state = packet["state"]
        previous = self.state
        self.state = state
        logged = state["account"] is not None
        self.pages.set_visible_child_name("home" if logged else "login")
        self.logout.set_sensitive(not state["busy"])
        self.submit.set_sensitive(not state["busy"])
        self.login_allow.set_sensitive(not state["busy"])
        self.submit.set_label("正在登录…" if state["busy"] else "登录")
        if not previous or logged != (previous["account"] is not None):
            self.login_allow.set_active(state["allow"])
            self.password.set_text("")
            if not logged:
                self.details.set_expanded(False)
                self.update_rows([])
                self.account.grab_focus()
        if logged:
            identity = GLib.markup_escape_text(state["identity"])
            self.identity.set_markup(f"<b>{identity}（本机）</b>")
            if previous.get("account") is None or previous["name"] != state["name"]:
                self.name.set_text(state["name"])
            self.allow.set_active(state["allow"])
            self.allow.set_sensitive(not state["busy"])
            self.rename_button.set_sensitive(not state["busy"])
            self.name.set_sensitive(not state["busy"])
            self.end.set_sensitive(state["end_incoming"] and not state["busy"])
            self.host_state.set_text(state["host"])
            self.update_rows(state["devices"])
            self.freshness.set_text(
                f'设备列表未更新 · 上次更新 {timestamp(state["updated"])}' if not state["fresh"]
                else "" if state["devices"] else "在另一台电脑登录同一账号，它就会出现在这里")
            self.freshness.set_visible(bool(self.freshness.get_text()))
            self.connection_controls()
            self.routes.set_text(state["paths"])
            self.services.set_text(state["services"])
            self.metrics.set_text(state["metrics"] or "")
            self.metrics.set_visible(bool(state["metrics"]))
            self.ssh.set_active(state["ssh"])
            self.ssh.set_sensitive(state["ssh_configured"] and not state["busy"])
        self.update_displays()
        self.error.set_text(state["error"])
        self.error.set_visible(bool(state["error"]))
        self.warning.set_text(f'旧密码服务 {state["legacy"]} 仍在运行。切换到账号被控前，请先停止并禁用该用户服务。' if state["legacy"] else "")
        self.warning.set_visible(bool(state["legacy"]))
        if packet["show"]:
            self.window.show()
            self.window.present()
        return False


def read_updates(panel):
    try:
        for line in sys.stdin:
            GLib.idle_add(panel.update, json.loads(line))
    finally:
        GLib.idle_add(Gtk.main_quit)


panel = Panel()
threading.Thread(target=read_updates, args=(panel,), daemon=True).start()
Gtk.main()
