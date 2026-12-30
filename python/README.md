# auto-house ( Python `@ah` Runtime )

Zero-dependency, zero-overhead `@ah` structural summary annotation and `Annotated[T, ah("...")]` runtime metadata helpers for Python projects managed by **[AutoHouse ( `ah` )](https://github.com/youba-eba/auto-house)**.

## Installation

```bash
pip install auto-house
```

> Note: This PyPI package ships the pure-Python `auto_house` annotation module ( `from auto_house import ah` ). To install the standalone Rust `ah` CLI & MCP AST engine, see the **[AutoHouse GitHub Repository](https://github.com/youba-eba/auto-house)**.

## Usage

```python
from dataclasses import dataclass
from typing import Annotated
from auto_house import ah, extract_field_ah_notes


@ah("Immutable wallet ledger state with daily limit guardrails")
@dataclass(frozen=True)
class WalletAccount:
    account_id: str
    balance_cents: Annotated[int, ah("Available settled balance in minor units")] = 0


@ah("Compute basis-point settlement fee with floor protection")
def fee_quote(amount_cents: int, bps: int = 30) -> int:
    return max(5, (amount_cents * bps + 9_999) // 10_000)


notes = extract_field_ah_notes(WalletAccount)
# {"balance_cents": "Available settled balance in minor units"}
```

## Key Properties

- **Zero Wrapper Overhead**: `@ah("...")` returns the target function or class unchanged at import time ( no wrapper frame, no `functools.wraps` indirection, and full `mypy` / `basedpyright` / `pydantic` compatibility ).
- **Strict Single-Line `<= 60`-Char Contract**: Enforces concise single-line Unicode summaries ( `AH_MAX_CHARS = 60` ) both at runtime and via AutoHouse's `tree-sitter` AST quality gate.

## License

Released under the **MIT + No Capture License ( MITNC-1.1 )** — © 2026 EBA AI.
