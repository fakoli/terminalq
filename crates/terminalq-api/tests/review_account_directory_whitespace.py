"""Closing review regression for the private account directory."""

import sqlite3
import unittest
from pathlib import Path

SCHEMA_PATH = Path(__file__).resolve().parent.parent / "src" / "accounts.sql"
# Unicode White_Space, matching Rust str::trim rather than Python's extra C0 separators.
WHITESPACE = (
    "\t\n\v\f\r \x85\xa0\u1680"
    + "".join(map(chr, range(0x2000, 0x200B)))
    + "\u2028\u2029\u202f\u205f\u3000"
)


class AccountWhitespaceTests(unittest.TestCase):
    def setUp(self):
        self.conn = sqlite3.connect(":memory:")
        self.addCleanup(self.conn.close)
        self.conn.executescript(SCHEMA_PATH.read_text(encoding="utf-8"))

    def insert(self, name, phc):
        self.conn.execute(
            "INSERT INTO accounts (principal_id, username, display_name, password_phc) "
            "VALUES ('prn_owner_human', 'owner', ?, ?)",
            (name, phc),
        )

    def test_rejects_untrimmed_names_and_blank_hashes(self):
        for space in WHITESPACE:
            with self.subTest(code_point=ord(space)):
                for name in (space, space + "Alice", "Alice" + space):
                    with self.assertRaisesRegex(sqlite3.IntegrityError, "accounts_display_name_format"):
                        self.insert(name, "nonempty")
                with self.assertRaisesRegex(sqlite3.IntegrityError, "accounts_password_phc_nonempty"):
                    self.insert("Alice", space)

    def test_update_enforces_the_same_rules_and_keeps_internal_spaces(self):
        self.insert("Alice\u2003Rivera", "nonempty")
        with self.assertRaisesRegex(sqlite3.IntegrityError, "accounts_display_name_format"):
            self.conn.execute("UPDATE accounts SET display_name = ?, revision = 2", ("Alice\v",))
        with self.assertRaisesRegex(sqlite3.IntegrityError, "accounts_password_phc_nonempty"):
            self.conn.execute("UPDATE accounts SET password_phc = ?, revision = 2", (WHITESPACE,))
        stored = self.conn.execute("SELECT display_name, revision FROM accounts").fetchone()
        self.assertEqual(stored, ("Alice\u2003Rivera", 1))


if __name__ == "__main__":
    unittest.main()
