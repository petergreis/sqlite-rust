"""A small parser for the subset of TCL used by SQLite's test files.

It splits a script into commands and words the way the TCL parser does
(braces, double quotes with backslash escapes, backslash-newline, comments)
but does not evaluate anything.  Words that need evaluation (containing `$`
or `[` outside braces) are reported so that callers can skip them.
"""


class Word:
    """One word of a command.

    text:   the word's value after TCL quoting rules, if it is a literal.
    braced: True if the word was in {braces}.
    dynamic: True if the word contains $ or [ substitutions (text is then
             the raw, unsubstituted text).
    """

    def __init__(self, text, braced=False, dynamic=False):
        self.text = text
        self.braced = braced
        self.dynamic = dynamic

    def __repr__(self):
        return f"Word({self.text!r}, braced={self.braced}, dynamic={self.dynamic})"


_ESC = {"a": "\a", "b": "\b", "f": "\f", "n": "\n", "r": "\r", "t": "\t", "v": "\v"}


def _backslash(s, i):
    """Decode the backslash sequence at s[i] ('\\').  Returns (text, next_i)."""
    c = s[i + 1] if i + 1 < len(s) else ""
    if c == "\n":
        j = i + 2
        while j < len(s) and s[j] in " \t":
            j += 1
        return " ", j
    if c in _ESC:
        return _ESC[c], i + 2
    if c == "x":
        j = i + 2
        while j < len(s) and j < i + 4 and s[j] in "0123456789abcdefABCDEF":
            j += 1
        if j > i + 2:
            return chr(int(s[i + 2 : j], 16)), j
        return "x", i + 2
    if c == "u":
        j = i + 2
        while j < len(s) and j < i + 6 and s[j] in "0123456789abcdefABCDEF":
            j += 1
        if j > i + 2:
            return chr(int(s[i + 2 : j], 16)), j
        return "u", i + 2
    if c in "01234567":
        j = i + 1
        while j < len(s) and j < i + 4 and s[j] in "01234567":
            j += 1
        return chr(int(s[i + 1 : j], 8) & 0xFF), j
    return c, i + 2


def _braced(s, i):
    """s[i] is '{'.  Returns (content, index after the closing brace).
    Backslash-newline inside braces becomes a space, as in TCL."""
    depth = 0
    j = i
    out = []
    while j < len(s):
        c = s[j]
        if c == "\\" and j + 1 < len(s):
            if s[j + 1] == "\n":
                t, j = _backslash(s, j)
                out.append(t)
                continue
            out.append(s[j : j + 2])
            j += 2
            continue
        if c == "{":
            depth += 1
            if depth > 1:
                out.append(c)
        elif c == "}":
            depth -= 1
            if depth == 0:
                return "".join(out), j + 1
            out.append(c)
        else:
            out.append(c)
        j += 1
    raise ValueError("unbalanced braces")


def _skip_bracket(s, j):
    """s[j] is '['; return index after the matching ']'."""
    depth = 0
    while j < len(s):
        if s[j] == "\\":
            j += 2
            continue
        if s[j] == "[":
            depth += 1
        elif s[j] == "]":
            depth -= 1
            if depth == 0:
                return j + 1
        elif s[j] == "{":
            _, j = _braced(s, j)
            continue
        j += 1
    raise ValueError("unbalanced brackets")


def parse_commands(script):
    """Split a script into commands; each command is a list of Words, with
    the line number where it starts."""
    s = script
    i = 0
    line = 1
    cmds = []
    while i < len(s):
        # skip whitespace and command separators
        while i < len(s) and s[i] in " \t\n;":
            if s[i] == "\n":
                line += 1
            i += 1
        if i >= len(s):
            break
        if s[i] == "#":
            while i < len(s) and s[i] != "\n":
                if s[i] == "\\" and i + 1 < len(s):
                    i += 1
                i += 1
            continue
        start_line = line
        words = []
        while i < len(s) and s[i] not in "\n;":
            if s[i] in " \t":
                i += 1
                continue
            if s[i] == "\\" and i + 1 < len(s) and s[i + 1] == "\n":
                _, i = _backslash(s, i)
                line += 1
                continue
            if s[i] == "{":
                text, j = _braced(s, i)
                line += s[i:j].count("\n")
                words.append(Word(text, braced=True))
                i = j
            elif s[i] == '"':
                j = i + 1
                out = []
                dynamic = False
                while j < len(s) and s[j] != '"':
                    if s[j] == "\\":
                        t, j = _backslash(s, j)
                        out.append(t)
                        continue
                    if s[j] in "$":
                        dynamic = True
                    if s[j] == "[":
                        dynamic = True
                        k = _skip_bracket(s, j)
                        out.append(s[j:k])
                        j = k
                        continue
                    out.append(s[j])
                    j += 1
                line += s[i:j].count("\n")
                words.append(Word("".join(out), dynamic=dynamic))
                i = j + 1
            else:
                j = i
                out = []
                dynamic = False
                while j < len(s) and s[j] not in " \t\n;":
                    if s[j] == "\\":
                        if j + 1 < len(s) and s[j + 1] == "\n":
                            break
                        t, j = _backslash(s, j)
                        out.append(t)
                        continue
                    if s[j] == "$":
                        dynamic = True
                    if s[j] == "[":
                        dynamic = True
                        k = _skip_bracket(s, j)
                        out.append(s[j:k])
                        j = k
                        continue
                    out.append(s[j])
                    j += 1
                words.append(Word("".join(out), dynamic=dynamic))
                i = j
        cmds.append((start_line, words))
    return cmds
