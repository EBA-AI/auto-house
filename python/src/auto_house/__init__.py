"""AutoHouse Python @ah structural annotation and runtime metadata helpers (`from auto_house import ah`)."""

from __future__ import annotations

from typing import Final, TypeVar, final, get_args, get_origin, get_type_hints

__version__: Final[str] = "0.8.0"

__all__ = [
    "AH_MAX_CHARS",
    "AhNote",
    "ah",
    "extract_ah_note",
    "extract_field_ah_notes",
    "validate_ah_summary",
]

AH_MAX_CHARS: Final[int] = 60

_T = TypeVar("_T")


def validate_ah_summary(summary: str) -> str:
    """Validate that an `ah(...)` summary obeys the strict single-line `<= 60`-char contract."""
    if not isinstance(summary, str):  # pyright: ignore[reportUnnecessaryIsInstance]
        raise TypeError(  # pyright: ignore[reportUnreachable]
            f"ah() summary must be a str, got {type(summary).__name__}"
        )
    if "\n" in summary or "\r" in summary:
        raise ValueError("ah() summary must be a single line (newlines are forbidden)")
    if not summary.strip():
        raise ValueError("ah() summary cannot be empty")
    length = len(summary)
    if length > AH_MAX_CHARS:
        raise ValueError(
            f"ah() summary exceeds {AH_MAX_CHARS} characters (got {length}): {summary!r}"
        )
    return summary


@final
class AhNote:
    """Immutable, hashable metadata marker and identity decorator returned by `ah("...")`."""

    __slots__ = ("summary",)
    summary: str  # pyright: ignore[reportUninitializedInstanceVariable]

    def __init__(self, summary: str) -> None:
        _ = validate_ah_summary(summary)
        object.__setattr__(self, "summary", summary)

    def __call__(self, obj: _T) -> _T:
        target: object = obj
        if isinstance(obj, (classmethod, staticmethod)):
            target = obj.__func__  # pyright: ignore[reportUnknownMemberType, reportUnknownVariableType]
        elif isinstance(obj, property) and obj.fget is not None:
            target = obj.fget
        try:
            setattr(target, "__ah_note__", self.summary)  # noqa: B010
        except (AttributeError, TypeError):
            pass
        return obj

    def __setattr__(self, name: str, value: object) -> None:  # pyright: ignore[reportImplicitOverride]
        raise AttributeError("AhNote is immutable")

    def __repr__(self) -> str:  # pyright: ignore[reportImplicitOverride]
        return f"ah({self.summary!r})"

    def __eq__(self, other: object) -> bool:  # pyright: ignore[reportImplicitOverride]
        if isinstance(other, AhNote):
            return self.summary == other.summary
        return NotImplemented

    def __hash__(self) -> int:  # pyright: ignore[reportImplicitOverride]
        return hash((AhNote, self.summary))


def ah(summary: str) -> AhNote:
    """Attach a concise, essential-only (`<= 60` chars, single-line) structural summary for `ah -e`.

    Usage:
    - Module summary ( top of file ): `ah("Core configuration and environment module")`
    - Class / Function / Method: `@ah("Verify 18-digit license key and sign JWT")`
    - Variable / Attribute: `MAX_RETRY: Annotated[int, ah("Maximum retry attempts")] = 3`
    """
    return AhNote(summary)


def extract_field_ah_notes(target: object) -> dict[str, str]:
    """Extract `{field_or_param_name: summary}` from `Annotated[..., ah("...")]` hints."""

    def _unwrap_note(cur: object) -> str | None:
        meta: tuple[object, ...] | None = getattr(cur, "__metadata__", None)
        if meta is not None:
            for item in meta:
                if isinstance(item, AhNote):
                    return item.summary
        if get_origin(cur) is not None:
            for arg in get_args(cur):  # pyright: ignore[reportAny]
                found = _unwrap_note(arg)  # pyright: ignore[reportAny]
                if found is not None:
                    return found
        return None

    hints: dict[str, object] = get_type_hints(target, include_extras=True)
    notes: dict[str, str] = {}
    for name, hint in hints.items():
        if name == "return":
            continue
        found = _unwrap_note(hint)
        if found is not None:
            notes[name] = found
    return notes


def extract_ah_note(target: object) -> str | None:
    """Return the runtime `@ah("...")` summary attached to a class, function, method, or property."""
    cur: object = target
    if isinstance(target, (classmethod, staticmethod)):
        cur = target.__func__  # pyright: ignore[reportUnknownMemberType, reportUnknownVariableType]
    elif isinstance(target, property) and target.fget is not None:
        cur = target.fget
    val: object = getattr(cur, "__ah_note__", None)
    return val if isinstance(val, str) else None
