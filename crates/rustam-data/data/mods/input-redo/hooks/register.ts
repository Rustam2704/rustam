// Redo for Claude Code's prompt box. Claude Code keeps what an undo left behind but has no way forward again
// (2.1.322: its input buffer is { pushToBuffer, undo, canUndo, clearBuffer }), so the way forward is kept here.
//
// The key: Demon Watcher sends REDO_KEY for Ctrl+Shift+Z (app/src/ui/terminal.rs, the constant of the same name) to
// a claude it started with this plugin. Ctrl+Shift+Z itself cannot be sent: Claude Code reads every Ctrl+Z as
// "suspend" before any binding. The character is from the Unicode private use area: no keyboard types it.
import type { Register } from 'claude-code'

const REDO_KEY = '\uE01A'

type Box = { text: string; cursor: number }

export const register: Register = (on) => {
  // the prompt box as the last event left it: what an undo is about to take away
  let box: Box = { text: '', cursor: 0 }
  // what the undos took away, the newest last; any other change of the text empties it, as in every editor
  let undone: Box[] = []

  on('prompt.edit', async ($, e, next) => {
    if (e.inputText === REDO_KEY) {
      // the answer is the box the editor shows: the undone text comes back as an edit of the person's own
      box = undone.pop() ?? { text: e.text, cursor: e.cursor }
      return box
    }
    // the key inside a burst of typed characters: they are an edit, and an edit leaves nothing to redo
    const typed = e.inputText.replaceAll(REDO_KEY, '')
    const r = await next(typed === e.inputText ? e : { ...e, inputText: typed })
    if (r.text !== e.text) undone = []
    box = { text: r.text, cursor: r.cursor }
    return r
  })

  on('prompt.change', ($, e, next) => {
    if (e.origin.kind !== 'undo') undone = []
    // an undo that left the text as it was took nothing away: there is nothing to give back for it
    else if (e.text !== box.text) undone.push(box)
    box = { text: e.text, cursor: e.cursor }
    return next(e)
  })
}
