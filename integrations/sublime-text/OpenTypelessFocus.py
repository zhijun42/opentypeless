import json
import os
import sys
import tempfile
import time

import sublime
import sublime_plugin


_directory = os.path.expanduser("~/Library/Caches/com.opentypeless.app/sublime-focus")
_file = os.path.join(_directory, "editor.json")
_editor = None
_running = False


def _publish():
    if not _running:
        return
    temporary_path = None
    try:
        os.makedirs(_directory, mode=0o700, exist_ok=True)
        editor = _editor
        eligible = (
            editor is not None
            and editor.is_valid()
            and editor.element() is None
            and not editor.is_loading()
            and not editor.is_read_only()
            and len(editor.sel()) == 1
            and editor.sel()[0].empty()
        )
        with tempfile.NamedTemporaryFile(mode="w", dir=_directory, delete=False) as stream:
            temporary_path = stream.name
            json.dump(
                {
                    "pid": os.getppid(),
                    "view": editor.id() if eligible else None,
                    "updated_ms": int(time.time() * 1000),
                },
                stream,
            )
        os.replace(temporary_path, _file)
    except OSError:
        if temporary_path:
            try:
                os.unlink(temporary_path)
            except OSError:
                pass


def _refresh():
    if _running:
        if _editor is not None:
            _publish()
        sublime.set_timeout(_refresh, 1000)


def plugin_loaded():
    global _running
    if sys.platform == "darwin":
        _running = True
        _publish()
        _refresh()


def plugin_unloaded():
    global _editor, _running
    _editor = None
    _publish()
    _running = False


class OpenTypelessFocusListener(sublime_plugin.EventListener):
    def on_activated(self, view):
        global _editor
        _editor = view if view.element() is None else None
        _publish()

    def on_deactivated(self, view):
        global _editor
        if _editor is not None and _editor.id() == view.id():
            _editor = None
            _publish()

    def on_selection_modified(self, view):
        if _editor is not None and _editor.id() == view.id():
            _publish()
