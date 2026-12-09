"""`-k` / `-m` filter expression parser and matcher (mirrors Rust `expr.rs`)."""

from __future__ import annotations

from typing import Any, Callable, List, Optional, Sequence, Tuple


class _FilterExpr:
    def __init__(self, kind: str, a: Any = None, b: Any = None) -> None:
        self.kind = kind
        self.a = a
        self.b = b

    @classmethod
    def parse(cls, text: str) -> "_FilterExpr":
        tokens = cls._tokenize(text)
        pos = [0]

        def peek() -> Optional[Tuple[str, str]]:
            return tokens[pos[0]] if pos[0] < len(tokens) else None

        def nxt() -> Tuple[str, str]:
            t = tokens[pos[0]]
            pos[0] += 1
            return t

        def parse_or() -> "_FilterExpr":
            left = parse_and()
            while peek() == ("OP", "or"):
                nxt()
                left = cls("or", left, parse_and())
            return left

        def parse_and() -> "_FilterExpr":
            left = parse_not()
            while peek() == ("OP", "and"):
                nxt()
                left = cls("and", left, parse_not())
            return left

        def parse_not() -> "_FilterExpr":
            if peek() == ("OP", "not"):
                nxt()
                return cls("not", parse_not())
            return parse_atom()

        def parse_atom() -> "_FilterExpr":
            tok = nxt()
            if tok[0] == "LP":
                e = parse_or()
                nxt()  # RP
                return e
            return cls("ident", tok[1])

        return parse_or()

    @staticmethod
    def _tokenize(text: str) -> List[Tuple[str, str]]:
        tokens: List[Tuple[str, str]] = []
        i = 0
        n = len(text)
        while i < n:
            ch = text[i]
            if ch.isspace():
                i += 1
            elif ch == "(":
                tokens.append(("LP", "("))
                i += 1
            elif ch == ")":
                tokens.append(("RP", ")"))
                i += 1
            elif ch in ("'", '"'):
                q = ch
                i += 1
                buf = []
                while i < n and text[i] != q:
                    if text[i] == "\\" and i + 1 < n:
                        i += 1
                    buf.append(text[i])
                    i += 1
                i += 1
                tokens.append(("IDENT", "".join(buf)))
            else:
                j = i
                while j < n and not text[j].isspace() and text[j] not in "()":
                    j += 1
                word = text[i:j]
                if word in ("and", "or", "not"):
                    tokens.append(("OP", word))
                else:
                    tokens.append(("IDENT", word))
                i = j
        return tokens

    def eval(self, matcher: Callable[[str], bool]) -> bool:
        if self.kind == "ident":
            return matcher(self.a)
        if self.kind == "not":
            return not self.a.eval(matcher)
        if self.kind == "and":
            return self.a.eval(matcher) and self.b.eval(matcher)
        if self.kind == "or":
            return self.a.eval(matcher) or self.b.eval(matcher)
        return False

    def eval_markers(self, markers: Sequence[str]) -> bool:
        mset = set(markers)
        return self.eval(lambda ident: ident in mset)

    def eval_keywords(self, haystack_lower: str, markers_lower: Sequence[str]) -> bool:
        def _match(ident: str) -> bool:
            needle = ident.lower()
            return needle in haystack_lower or any(needle in m for m in markers_lower)

        return self.eval(_match)
