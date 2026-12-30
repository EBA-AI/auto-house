"""Python runtime unit tests for `from auto_house import ah`."""

from __future__ import annotations

import unittest
from dataclasses import dataclass
from typing import Annotated, ClassVar, Final, Optional, get_type_hints

from auto_house import (
    AH_MAX_CHARS,
    AhNote,
    ah,
    extract_field_ah_notes,
    validate_ah_summary,
)

ah("Python runtime annotation contract unit tests")


class TestAhRuntime(unittest.TestCase):
    def test_constants_and_basic_note(self) -> None:
        self.assertEqual(AH_MAX_CHARS, 60)
        note = ah("Core runtime configuration")
        self.assertIsInstance(note, AhNote)
        self.assertEqual(note.summary, "Core runtime configuration")
        self.assertEqual(repr(note), "ah('Core runtime configuration')")
        self.assertEqual(note, ah("Core runtime configuration"))
        self.assertEqual(hash(note), hash(ah("Core runtime configuration")))

    def test_zero_overhead_identity_decorator(self) -> None:
        def raw_fn(x: int) -> int:
            return x + 1

        decorated = ah("Increment integer counter")(raw_fn)
        self.assertIs(decorated, raw_fn)

        @ah("Order line item model")
        @dataclass
        class Item:
            price: Annotated[int, ah("Unit price in minor currency units")] = 100

            @ah("Construct default line item")
            @classmethod
            def build(cls) -> Item:
                return cls(price=200)

            @property
            @ah("Compute doubled unit price")
            def double(self) -> int:
                return self.price * 2

        item = Item.build()
        self.assertEqual(item.price, 200)
        self.assertEqual(item.double, 400)

        hints: dict[str, object] = get_type_hints(Item, include_extras=True)
        meta: tuple[object, ...] = getattr(hints["price"], "__metadata__", ())
        self.assertIn(ah("Unit price in minor currency units"), meta)
        self.assertEqual(
            extract_field_ah_notes(Item),
            {"price": "Unit price in minor currency units"},
        )
        import auto_house as pkg

        self.assertEqual(pkg.extract_ah_note(raw_fn), "Increment integer counter")
        self.assertEqual(pkg.extract_ah_note(Item), "Order line item model")
        self.assertEqual(pkg.extract_ah_note(Item.__dict__["build"]), "Construct default line item")
        self.assertEqual(pkg.extract_ah_note(Item.double), "Compute doubled unit price")
        self.assertEqual(validate_ah_summary("Concise summary"), "Concise summary")

    def test_wrapped_annotated_field_extraction(self) -> None:
        class WrappedConfig:
            max_retries: ClassVar[Annotated[int, ah("Class-wide retry ceiling")]] = 5
            api_key: Final[Annotated[str, ah("Immutable service API token")]] = "k_live"
            fallback_host: Annotated[str, ah("Optional failover endpoint")] | None = None
            legacy_port: Optional[Annotated[int, ah("Legacy TCP fallback port")]] = None  # noqa: UP045
            unannotated: int = 1

        self.assertEqual(
            extract_field_ah_notes(WrappedConfig),
            {
                "max_retries": "Class-wide retry ceiling",
                "api_key": "Immutable service API token",
                "fallback_host": "Optional failover endpoint",
                "legacy_port": "Legacy TCP fallback port",
            },
        )

    def test_strict_60_char_and_single_line_limits(self) -> None:
        from collections.abc import Callable

        runtime_ah: Callable[..., AhNote] = ah
        # 60 multi-byte Unicode codepoints (2-byte BMP and 4-byte astral) succeed
        ok_bmp = runtime_ah("λ" * 60)
        self.assertEqual(len(ok_bmp.summary), 60)
        ok_astral = runtime_ah("🚀" * 60)
        self.assertEqual(len(ok_astral.summary), 60)

        # 61 Unicode codepoints raise ValueError
        with self.assertRaisesRegex(ValueError, "exceeds 60 characters"):
            _ = runtime_ah("λ" * 61)
        with self.assertRaisesRegex(ValueError, "exceeds 60 characters"):
            _ = runtime_ah("🚀" * 61)

        # Newlines raise ValueError
        with self.assertRaisesRegex(ValueError, "newlines are forbidden"):
            _ = runtime_ah("line one\nline two")
        with self.assertRaisesRegex(ValueError, "newlines are forbidden"):
            _ = runtime_ah("line one\rline two")

        # Empty or whitespace raises ValueError
        with self.assertRaisesRegex(ValueError, "cannot be empty"):
            _ = runtime_ah("")
        with self.assertRaisesRegex(ValueError, "cannot be empty"):
            _ = runtime_ah("   ")

        # Non-str raises TypeError at runtime
        with self.assertRaises(TypeError):
            _ = runtime_ah(123)

        # Immutable instance guard
        with self.assertRaises(AttributeError):
            ok_bmp.summary = "mutated"

    def test_pure_annotation_surface_without_cli_coupling(self) -> None:
        import auto_house as pkg

        self.assertTrue(isinstance(pkg.__version__, str) and len(pkg.__version__) >= 5)
        self.assertEqual(
            sorted(pkg.__all__),
            [
                "AH_MAX_CHARS",
                "AhNote",
                "ah",
                "extract_ah_note",
                "extract_field_ah_notes",
                "validate_ah_summary",
            ],
        )
        self.assertEqual(pkg.extract_ah_note(TestAhRuntime), None)
        self.assertFalse(hasattr(pkg, "find_ah_binary"))
        self.assertFalse(hasattr(pkg, "run_ah"))

    def test_pydantic_v2_compatibility_if_installed(self) -> None:
        try:
            from pydantic import BaseModel, Field
        except ImportError:
            self.skipTest("pydantic not installed")

        @ah("Order creation request payload")
        class OrderReq(BaseModel):
            channel: Annotated[str, ah("Payment gateway identifier")]
            amount: Annotated[int, Field(gt=0), ah("Settlement amount in cents")] = 100

        req = OrderReq(channel="zpay", amount=250)
        self.assertEqual(req.model_dump(), {"channel": "zpay", "amount": 250})
        schema = req.model_json_schema()
        props: object = schema.get("properties")
        self.assertIsInstance(props, dict)
        if isinstance(props, dict):
            self.assertIn("channel", props)
            self.assertIn("amount", props)


if __name__ == "__main__":
    unittest.main()
