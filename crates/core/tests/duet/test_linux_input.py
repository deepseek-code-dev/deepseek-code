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
    n.get_attributes.return_value = {}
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

    def fill(self, text='body'):
        self.entry.get_character_count.return_value = len(text)
        self.entry.get_text.return_value = text

    def test_empty_feedback_only_then_new_or_replaced_send(self):
        self.group.children.remove(self.send)
        stamp, kind = helper.composer(self.frame, '')
        self.assertEqual(kind, 'paste')
        other = node('push button', 'Voice')
        self.group.children.append(other)
        other.get_action_name.return_value = 'other'
        helper.composer(self.frame, '', pin=stamp)
        self.fill()
        self.refuse('body')  # Feedback and an unrelated control never count.
        self.group.children[-1] = self.send
        helper.composer(self.frame, 'body', pin=stamp)
        self.group.children[-1] = node('push button', 'Send')
        helper.composer(self.frame, 'body', pin=stamp)
        self.group.children.pop()
        self.refuse('body')

    def test_disabled_empty_send_is_not_permission_to_submit(self):
        self.send.flags.remove(S.ENABLED)
        stamp, _ = helper.composer(self.frame, '')
        self.fill()
        self.refuse('body')
        self.group.children[-1] = node('tool bar', '', node('push button', 'Send'))
        helper.composer(self.frame, 'body', pin=stamp)

    def test_never_accept_feedback_or_unrelated_button(self):
        self.group.children.remove(self.send)
        self.frame.children.append(self.send)
        self.refuse()
        self.fill()
        self.refuse('body')
        self.frame.children = [self.title, node('panel', '', self.group, self.send)]
        self.refuse('body')
        self.frame.children = [self.title, self.group]
        self.group.children.append(node('panel', '', self.send))
        self.refuse('body')

    def test_visible_unique_heading_not_link_history_or_message(self):
        for other in [node('static', 'Claude Duet'), node('label', 'Claude Duet'),
                      node('link', '', self.title), node('log', '', self.title),
                      node('article', '', self.title), node('button', 'Claude Duet')]:
            self.frame.children[0] = other
            self.refuse()
        header = node('landmark', '', node('static', 'Claude Duet'))
        header.get_attributes.return_value = {'xml-roles': 'banner'}
        self.frame.children[0] = header
        helper.composer(self.frame, '')
        self.frame.children.append(self.title)
        self.refuse()
        self.frame.children.remove(header)
        self.title.flags.remove(S.SHOWING)
        self.refuse()

    def test_filled_requires_one_live_primary_and_focused_editor(self):
        self.fill()
        for flag in [S.VISIBLE, S.SHOWING, S.ENABLED, S.SENSITIVE]:
            self.send.flags.remove(flag)
            self.refuse('body')
            self.send.flags.add(flag)
        for flag in [S.STALE, S.BUSY, S.DEFUNCT]:
            self.send.flags.add(flag)
            self.refuse('body')
            self.send.flags.remove(flag)
        self.group.children.append(node('button', 'Send'))
        self.refuse('body')
        self.group.children.pop()
        self.send.get_action_name.return_value = 'click'
        self.refuse('body')
        self.send.get_action_name.return_value = 'press'
        self.entry.flags.remove(S.FOCUSED)
        self.refuse('body')

    def test_pin_rejects_changed_window_frame_editor_or_group(self):
        stamp, _ = helper.composer(self.frame, '', (1, 2))
        self.fill()
        self.assertRaises(helper.Refusal, helper.composer, self.frame, 'body', (1, 3), stamp)
        for target in [self.frame, self.entry, self.group]:
            with patch.object(target, 'path', 'new'):
                self.assertRaisesRegex(helper.Refusal, 'composer changed', helper.composer,
                                       self.frame, 'body', (1, 2), stamp)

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

    def run_helper(self, action):
        with patch.dict('os.environ', DISPLAY=':0', XDG_SESSION_TYPE='x11'), \
                patch.object(helper.display, 'Display') as connect, \
                patch.object(helper, 'frame_for', return_value=self.frame), \
                patch.object(helper, 'foreground'), patch.object(helper, 'paste') as paste, \
                patch.object(helper.time, 'sleep') as pause:
            kind, pin = helper.run('check', 1, 2, b'').split()
            self.assertEqual(kind, 'paste')
            self.assertRaises(helper.Refusal, helper.run, 'paste', 1, 2, b'body')
            paste.assert_not_called()
            action(paste, pause, pin)
            self.assertTrue(connect.return_value.close.called)

    def test_unconfirmed_write_is_not_replayed(self):
        def timeout(paste, pause, pin):
            with patch.object(helper.time, 'monotonic', side_effect=[0, 1, 3]):
                self.assertRaises(helper.Pending, helper.run, 'paste', 1, 2, b'body', pin)
            pause.assert_called_once()
            paste.assert_called_once()
        self.run_helper(timeout)

    def test_late_text_and_send_only_retry_observation(self):
        self.group.children.pop()

        def settle(paste, pause, pin):
            def advance(_):
                if pause.call_count == 1:
                    self.fill()
                else:
                    self.group.children.append(self.send)
            pause.side_effect = advance
            self.assertEqual(helper.run('paste', 1, 2, b'body', pin), 'matched; not submitted')
            self.assertEqual(pause.call_count, 2)
            self.entry.path = 'replacement'
            self.assertRaisesRegex(helper.Refusal, 'composer changed', helper.run,
                                   'verify', 1, 2, b'body', pin)
            self.assertEqual(pause.call_count, 2)
            paste.assert_called_once()
        self.run_helper(settle)


if __name__ == '__main__':
    unittest.main(verbosity=2)
