from __future__ import annotations

from typing import Annotated

from auto_house import ah
from showcase_ledger import (  # pyright: ignore[reportImplicitRelativeImport]
    FEE_BPS_DEFAULT,
    WalletAccount,
    wallet_open,
    wallet_transfer,
)

ah("End-to-end settlement batch flow entry script")

FLOW_BATCH_ID: Annotated[str, ah("Current settlement batch correlation tag")] = "BATCH-2026-03"


@ah("Execute paired wallet transfers and return final balances")
def flow_settle_pair(
    sender_id: str,
    receiver_id: str,
    amount_cents: int,
) -> tuple[WalletAccount, WalletAccount, int]:
    sender = wallet_open(sender_id, initial_cents=50_000)
    receiver = wallet_open(receiver_id, initial_cents=5_000)
    return wallet_transfer(sender, receiver, amount_cents, bps=FEE_BPS_DEFAULT)


def flow_format_receipt(
    sender: WalletAccount,
    receiver: WalletAccount,
    fee_cents: int,
) -> str:
    state_tag = "FUNDED" if sender.account_is_funded else "EMPTY"
    return (
        f"[{FLOW_BATCH_ID}|{sender.currency}|{state_tag}] "
        f"{sender.account_id}={sender.balance_cents}c "
        f"-> {receiver.account_id}={receiver.balance_cents}c (fee={fee_cents}c)"
    )


if __name__ == "__main__":
    settled_sender, settled_receiver, settled_fee = flow_settle_pair(
        "acct_alpha",
        "acct_beta",
        amount_cents=12_500,
    )
    RECEIPT_LINE = flow_format_receipt(settled_sender, settled_receiver, settled_fee)
    print(RECEIPT_LINE)
