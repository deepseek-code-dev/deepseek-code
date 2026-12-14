"""Synthetic AT-SPI nodes only. These tests never open a display or bus."""

import importlib.util
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

path = Path(__file__).parents[2] / 'src/skills/bundled/skills/duet/scripts/linux_input.py'
spec = importlib.util.spec_from_file_location('linux_input', path)
helper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helper)
S = helper.S


def node(role, name='', *children):
    n = Mock()
    n.path = str(id(n))
    n.app = SimpleNamespace(bus_name='fixture')
    n.children = list(children)
    n.get_child_count.side_effect = n.children.__len__
    n.get_child_at_index.side_effect = n.children.__getitem__
    n.get_role_name.return_value = role
    n.get_name.return_value = name
    n.get_action_name.return_value = 'press'
    n.get_interfaces.return_value = {'Text', 'Action'}
    n.flags = {S.SHOWING, S.VISIBLE, S.ENABLED, S.SENSITIVE}
    n.get_state_set.return_value.get_states.return_value = n.flags
    n.get_character_count.return_value = 0
    n.get_text.return_value = ''
    return n


class InputTests(unittest.TestCase):
    def setUp(self):
        self.title = node('heading', 'Claude Duet')
        self.entry = node('entry', 'Message Claude Duet')
        self.entry.flags.update((S.EDITABLE, S.FOCUSED))
        self.send = node('push button', 'Send')
        self.group = node('panel', '', self.entry, self.send)
        self.frame = node('frame', '', self.title, self.group, node('push button', 'Send feedback'))

    def refuse(self, expected=''):
        self.assertRaises(helper.Refusal, helper.composer, self.frame, expected)

    def test_interfaces_are_not_fallbacks(self):
        self.assertEqual(helper.composer(self.frame, '')[-1], 'paste')
        self.entry.get_interfaces.return_value.add('EditableText')
        self.assertEqual(helper.composer(self.frame, '')[-1], 'setter')
        self.entry.get_interfaces.return_value.remove('Text')
        self.refuse()

    def test_empty_requires_both_reads_and_verify_is_exact(self):
        text = '「quote」\n\n  $(literal) 😀'
        self.entry.get_text.return_value = text
        self.refuse()
        self.entry.get_character_count.return_value = len(text)
        self.refuse(text + ' ')
        helper.composer(self.frame, text)
        self.entry.get_text.assert_called_with(0, -1)
        self.send.flags.remove(S.ENABLED)
        self.refuse(text)
        self.entry.get_text.return_value = ''
        self.entry.get_character_count.return_value = -1
        self.refuse()

    def test_never_accept_feedback_or_unrelated_button(self):
        self.group.children.remove(self.send)
        self.refuse()
        self.frame.children.append(self.send)
        self.refuse()

    def test_refuse_duplicate_busy_attachment_and_foreign_nodes(self):
        for extra in [node('entry', 'Message Claude Duet'), node('push button', 'Send'),
                      node('push button', 'Stop generating'), node('button', 'Remove file')]:
            self.group.children.append(extra)
            self.refuse()
            self.group.children.pop()
        self.entry.app.bus_name = 'foreign'
        self.refuse()

    def test_refuse_stale_focus_state_title_or_action(self):
        for flag in [S.FOCUSED, S.EDITABLE, S.ENABLED, S.SENSITIVE, S.SHOWING, S.VISIBLE]:
            self.entry.flags.remove(flag)
            self.refuse()
            self.entry.flags.add(flag)
        self.send.get_action_name.return_value = 'jump'
        self.refuse()
        self.send.get_action_name.return_value = 'press'
        self.title.get_name.return_value = 'Claude'
        self.refuse()

    def test_blank_or_invalid_input_stops_before_display(self):
        with patch.object(helper.display, 'Display') as connect:
            for data in [b'', b'  \n', b'x\0y', b'x' * 65537, b'\xff']:
                self.assertRaises((helper.Refusal, UnicodeError), helper.run, 'paste', 1, 2, data)
            connect.assert_not_called()

    def test_unconfirmed_write_is_not_replayed(self):
        with patch.dict('os.environ', DISPLAY=':0', XDG_SESSION_TYPE='x11'), \
                patch.object(helper.display, 'Display') as connect, \
                patch.object(helper, 'frame_for', return_value=self.frame), \
                patch.object(helper, 'foreground'), patch.object(helper, 'paste') as paste:
            self.assertRaises(helper.Refusal, helper.run, 'paste', 1, 2, b'body')
            paste.assert_called_once()
            connect.return_value.close.assert_called_once()


if __name__ == '__main__':
    unittest.main(verbosity=2)
