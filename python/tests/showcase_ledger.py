from __future__ import annotations

from dataclasses import dataclass, replace
from typing import Annotated, Final

from auto_house import ah

ah("Multi-currency wallet ledger & fee settlement showcase")

WALLET_BASE_CURRENCY: Final[str] = "USD"
WALLET_MAX_DAILY_CENTS: Annotated[int, ah("Per-account single-transfer ceiling in cents")] = 500_000

FEE_BPS_DEFAULT: Annotated[int, ah("Default settlement fee rate in basis points")] = 30
FEE_MIN_CENTS: Final[int] = 5


class LedgerLimitError(ValueError):
    pass


def fee_clamp(raw_cents: int) -> int:
    return max(FEE_MIN_CENTS, raw_cents)


@ah("Compute basis-point settlement fee with floor protection")
def fee_quote(amount_cents: int, bps: int = FEE_BPS_DEFAULT) -> int:
    if amount_cents <= 0:
        raise ValueError("amount_cents must be positive")
    raw = (amount_cents * bps) // 10_000
    return fee_clamp(raw)


@ah("Immutable wallet ledger state with daily limit guardrails")
@dataclass(frozen=True)
class WalletAccount:
    account_id: str
    balance_cents: Annotated[int, ah("Available settled balance in minor units")] = 0
    currency: str = WALLET_BASE_CURRENCY

    @classmethod
    def account_seed(cls, account_id: str, initial_cents: int = 0) -> WalletAccount:
        if initial_cents < 0:
            raise ValueError("initial_cents cannot be negative")
        return cls(account_id=account_id, balance_cents=initial_cents)

    @property
    def account_is_funded(self) -> bool:
        return self.balance_cents > 0

    def account_credit(self, delta_cents: int) -> WalletAccount:
        if delta_cents <= 0:
            raise ValueError("delta_cents must be positive")
        return replace(self, balance_cents=self.balance_cents + delta_cents)

    @ah("Debit amount plus fee while enforcing daily ceiling")
    def account_debit(self, amount_cents: int, fee_cents: int) -> WalletAccount:
        total = amount_cents + fee_cents
        if amount_cents > WALLET_MAX_DAILY_CENTS:
            raise LedgerLimitError("transfer exceeds WALLET_MAX_DAILY_CENTS")
        if total > self.balance_cents:
            raise LedgerLimitError("insufficient settled balance")
        return replace(self, balance_cents=self.balance_cents - total)


def wallet_open(account_id: str, initial_cents: int = 10_000) -> WalletAccount:
    return WalletAccount.account_seed(account_id, initial_cents)


@ah("Settle atomic transfer between wallets with fee deduction")
def wallet_transfer(
    sender: WalletAccount,
    receiver: WalletAccount,
    amount_cents: int,
    bps: int = FEE_BPS_DEFAULT,
) -> tuple[WalletAccount, WalletAccount, int]:
    fee_cents = fee_quote(amount_cents, bps=bps)
    next_sender = sender.account_debit(amount_cents, fee_cents)
    next_receiver = receiver.account_credit(amount_cents)
    return next_sender, next_receiver, fee_cents


def wallet_audit_total(accounts: list[WalletAccount]) -> int:
    return sum(acct.balance_cents for acct in accounts)
