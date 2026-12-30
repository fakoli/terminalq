#!/usr/bin/env python3
"""Exercise the private TerminalQ account directory DDL with stdlib sqlite3."""

from __future__ import annotations

import sqlite3
import unittest
from pathlib import Path

# Resolve the schema relative to this test file, not the process cwd.
SCHEMA_PATH = Path(__file__).resolve().parent.parent / "src" / "accounts.sql"

OWNER_ID = "prn_owner_human"
MEMBER_ID = "prn_user_" + "0123456789abcdef0123456789abcdef"
OTHER_MEMBER_ID = "prn_user_" + "fedcba9876543210fedcba9876543210"
PHC_A = "$argon2id$v=19$test-only$hash-a"
PHC_B = "$argon2id$v=19$test-only$hash-b"

COLUMNS = (
    "principal_id",
    "username",
    "display_name",
    "password_phc",
    "enabled",
    "must_change",
    "revision",
)


def member_id(index: int) -> str:
    """Return a valid principal id with exactly 32 lowercase hex digits."""
    return "prn_user_" + f"{index:032x}"


class AccountDirectoryTests(unittest.TestCase):
    def setUp(self) -> None:
        self.conn = sqlite3.connect(":memory:")
        self.conn.executescript(SCHEMA_PATH.read_text(encoding="utf-8"))

    def tearDown(self) -> None:
        self.conn.close()

    def insert_account(
        self,
        *,
        principal_id: str,
        username: str,
        display_name: str = "Test User",
        password_phc: str = PHC_A,
        enabled: int = 1,
        must_change: int = 0,
        revision: int = 1,
    ) -> None:
        self.conn.execute(
            "INSERT INTO accounts "
            "(principal_id, username, display_name, password_phc, "
            "enabled, must_change, revision) "
            "VALUES (?, ?, ?, ?, ?, ?, ?)",
            (
                principal_id,
                username,
                display_name,
                password_phc,
                enabled,
                must_change,
                revision,
            ),
        )

    def fetch_account(self, principal_id: str) -> tuple:
        return self.conn.execute(
            "SELECT principal_id, username, display_name, password_phc, "
            "enabled, must_change, revision "
            "FROM accounts WHERE principal_id = ?",
            (principal_id,),
        ).fetchone()

    def test_schema_is_one_strict_accounts_table(self) -> None:
        tables = self.conn.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name"
        ).fetchall()
        self.assertEqual(tables, [("accounts",)])

        table_row = self.conn.execute(
            "SELECT sql FROM sqlite_master "
            "WHERE type = 'table' AND name = 'accounts'"
        ).fetchone()
        self.assertIsNotNone(table_row)
        table_sql = table_row[0]
        self.assertRegex(table_sql, r"(?is)\bCREATE\s+TABLE\s+accounts\b")
        self.assertRegex(table_sql, r"(?is)\bSTRICT\s*;?\s*$")

        columns = self.conn.execute("PRAGMA table_info(accounts)").fetchall()
        self.assertEqual(
            [(row[1], row[2], row[3], row[4], row[5]) for row in columns],
            [
                ("principal_id", "TEXT", 1, None, 1),
                ("username", "TEXT", 1, None, 0),
                ("display_name", "TEXT", 1, None, 0),
                ("password_phc", "TEXT", 1, None, 0),
                ("enabled", "INTEGER", 1, "1", 0),
                ("must_change", "INTEGER", 1, "0", 0),
                ("revision", "INTEGER", 1, "1", 0),
            ],
        )
        self.assertNotIn("role", [row[1] for row in columns])

        triggers = {
            row[0]
            for row in self.conn.execute(
                "SELECT name FROM sqlite_master WHERE type = 'trigger'"
            ).fetchall()
        }
        self.assertTrue(
            {
                "accounts_insert_conflict_guard",
                "accounts_owner_insert_guard",
                "accounts_identity_immutable",
                "accounts_revision_advance_once",
                "accounts_owner_update_guard",
                "accounts_owner_delete_guard",
            }.issubset(triggers)
        )

        schema_text = SCHEMA_PATH.read_text(encoding="utf-8")
        self.assertNotRegex(schema_text, r"(?i)\bINSERT\s+INTO\b")

    def test_accepts_owner_and_member_with_defaults(self) -> None:
        self.insert_account(
            principal_id=OWNER_ID, username="owner", display_name="Owner"
        )
        self.assertEqual(
            self.fetch_account(OWNER_ID),
            (OWNER_ID, "owner", "Owner", PHC_A, 1, 0, 1),
        )

        self.insert_account(
            principal_id=MEMBER_ID, username="alice_01", display_name="Alice"
        )
        row = self.fetch_account(MEMBER_ID)
        self.assertEqual(row, (MEMBER_ID, "alice_01", "Alice", PHC_A, 1, 0, 1))
        self.assertEqual(
            [type(value) for value in row],
            [str, str, str, str, int, int, int],
        )

    def test_accepts_username_and_display_name_boundaries(self) -> None:
        self.insert_account(
            principal_id=member_id(1), username="abc", display_name="A" * 80
        )
        self.insert_account(
            principal_id=member_id(2),
            username="a" * 32,
            display_name="B" * 80,
        )
        self.insert_account(
            principal_id=member_id(3), username="a0_-z", display_name="C"
        )
        count = self.conn.execute("SELECT count(*) FROM accounts").fetchone()[0]
        self.assertEqual(count, 3)

    def test_rejects_invalid_usernames(self) -> None:
        invalid_usernames = (
            "",
            "ab",
            "a" * 33,
            "Owner",
            "1alice",
            "_alice",
            "-alice",
            "alice.bob",
            "alice bob",
            "alice@bob",
            "alice!",
            "\u00e1lice",
        )
        for index, username in enumerate(invalid_usernames, start=1):
            with self.subTest(username=username):
                with self.assertRaises(sqlite3.IntegrityError):
                    self.insert_account(
                        principal_id=member_id(index), username=username
                    )

    def test_enforces_unique_username_and_principal_id(self) -> None:
        self.insert_account(principal_id=OWNER_ID, username="owner")
        self.insert_account(principal_id=MEMBER_ID, username="alice")

        with self.assertRaises(sqlite3.IntegrityError):
            self.insert_account(principal_id=member_id(1), username="alice")

        with self.assertRaises(sqlite3.IntegrityError):
            self.insert_account(
                principal_id=OWNER_ID, username="owner_duplicate"
            )

        with self.assertRaises(sqlite3.IntegrityError):
            self.insert_account(
                principal_id=MEMBER_ID,
                username="alice_duplicate",
            )

    def test_rejects_invalid_principal_ids(self) -> None:
        invalid_principal_ids = (
            "owner",
            "prn_owner_human_extra",
            "prn_admin_" + "0" * 32,
            "prn_user_",
            "prn_user_" + "a" * 31,
            "prn_user_" + "a" * 33,
            "prn_user_" + "A" * 32,
            "prn_user_" + "g" * 32,
            "prn_user_" + "0" * 31 + "-",
            "prn_user_" + "0" * 31 + "\n",
        )
        for index, principal_id in enumerate(invalid_principal_ids, start=1):
            with self.subTest(principal_id=principal_id):
                with self.assertRaises(sqlite3.IntegrityError):
                    self.insert_account(
                        principal_id=principal_id, username=f"user{index}"
                    )

    def test_rejects_invalid_display_names_and_password_hashes(self) -> None:
        invalid_display_names = (
            "",
            " ",
            "  ",
            " Alice",
            "Alice ",
            "\tAlice",
            "Alice\n",
            "A" * 81,
        )
        for index, display_name in enumerate(invalid_display_names, start=1):
            with self.subTest(display_name=display_name):
                with self.assertRaises(sqlite3.IntegrityError):
                    self.insert_account(
                        principal_id=member_id(index),
                        username=f"user{index}",
                        display_name=display_name,
                    )

        invalid_password_hashes = ("", " ", "\t", "\n")
        offset = len(invalid_display_names)
        for index, password_phc in enumerate(invalid_password_hashes, start=1):
            with self.subTest(password_phc=password_phc):
                with self.assertRaises(sqlite3.IntegrityError):
                    self.insert_account(
                        principal_id=member_id(offset + index),
                        username=f"hash{index}",
                        password_phc=password_phc,
                    )

    def test_rejects_invalid_flags_revision_and_null_values(self) -> None:
        invalid_values = (
            ("enabled", 2),
            ("enabled", -1),
            ("enabled", "yes"),
            ("must_change", 2),
            ("must_change", -1),
            ("must_change", "no"),
            ("revision", 0),
            ("revision", -1),
        )
        for index, (column, value) in enumerate(invalid_values, start=1):
            with self.subTest(column=column, value=value):
                arguments = {
                    "principal_id": member_id(index),
                    "username": f"user{index}",
                    "display_name": "Test User",
                    "password_phc": PHC_A,
                    "enabled": 1,
                    "must_change": 0,
                    "revision": 1,
                }
                arguments[column] = value
                with self.assertRaises(sqlite3.IntegrityError):
                    self.conn.execute(
                        "INSERT INTO accounts "
                        "(principal_id, username, display_name, password_phc, "
                        "enabled, must_change, revision) "
                        "VALUES (?, ?, ?, ?, ?, ?, ?)",
                        tuple(arguments[name] for name in COLUMNS),
                    )

        for index, column in enumerate(COLUMNS, start=100):
            with self.subTest(null_column=column):
                arguments = {
                    "principal_id": member_id(index),
                    "username": f"null{index}",
                    "display_name": "Test User",
                    "password_phc": PHC_A,
                    "enabled": 1,
                    "must_change": 0,
                    "revision": 1,
                }
                arguments[column] = None
                with self.assertRaises(sqlite3.IntegrityError):
                    self.conn.execute(
                        "INSERT INTO accounts "
                        "(principal_id, username, display_name, password_phc, "
                        "enabled, must_change, revision) "
                        "VALUES (?, ?, ?, ?, ?, ?, ?)",
                        tuple(arguments[name] for name in COLUMNS),
                    )

    def test_rejects_embedded_nul_in_text_columns(self) -> None:
        invalid_rows = (
            {"principal_id": member_id(50) + "\x00"},
            {"username": "ali\x00ce"},
            {"display_name": "Ali\x00ce"},
            {"password_phc": PHC_A + "\x00"},
        )
        for index, overrides in enumerate(invalid_rows, start=1):
            arguments = {
                "principal_id": member_id(index),
                "username": f"nul{index}",
                "display_name": "Test User",
                "password_phc": PHC_A,
                "enabled": 1,
                "must_change": 0,
                "revision": 1,
            }
            arguments.update(overrides)
            with self.subTest(overrides=overrides):
                with self.assertRaises(sqlite3.IntegrityError):
                    self.conn.execute(
                        "INSERT INTO accounts "
                        "(principal_id, username, display_name, password_phc, "
                        "enabled, must_change, revision) "
                        "VALUES (?, ?, ?, ?, ?, ?, ?)",
                        tuple(arguments[name] for name in COLUMNS),
                    )

    def test_rejects_replacement_inserts_sharing_identity_or_username(self) -> None:
        self.insert_account(principal_id=OWNER_ID, username="owner")
        self.insert_account(principal_id=MEMBER_ID, username="alice")
        original_rows = {
            OWNER_ID: self.fetch_account(OWNER_ID),
            MEMBER_ID: self.fetch_account(MEMBER_ID),
        }

        conflicting_inserts = (
            (MEMBER_ID, "mallory", PHC_B),
            (OWNER_ID, "owner2", PHC_B),
            (member_id(60), "alice", PHC_B),
            (member_id(61), "owner", PHC_B),
        )
        for principal_id, username, password_phc in conflicting_inserts:
            with self.subTest(principal_id=principal_id, username=username):
                with self.assertRaises(sqlite3.IntegrityError):
                    self.conn.execute(
                        "INSERT OR REPLACE INTO accounts "
                        "(principal_id, username, display_name, password_phc, "
                        "enabled, must_change, revision) "
                        "VALUES (?, ?, 'Replacement', ?, 1, 0, 1)",
                        (principal_id, username, password_phc),
                    )

        for principal_id, row in original_rows.items():
            self.assertEqual(self.fetch_account(principal_id), row)

        # Normal inserts and updates still work after rejected replacements.
        self.insert_account(principal_id=member_id(62), username="bob")
        self.conn.execute(
            "UPDATE accounts SET display_name = 'Alice B', "
            "revision = revision + 1 WHERE principal_id = ?",
            (MEMBER_ID,),
        )
        self.assertEqual(
            self.fetch_account(MEMBER_ID),
            (MEMBER_ID, "alice", "Alice B", PHC_A, 1, 0, 2),
        )

    def test_rejects_invalid_owner_initial_state(self) -> None:
        with self.assertRaises(sqlite3.IntegrityError):
            self.insert_account(
                principal_id=OWNER_ID, username="owner", enabled=0
            )
        with self.assertRaises(sqlite3.IntegrityError):
            self.insert_account(
                principal_id=OWNER_ID, username="owner", must_change=1
            )
        with self.assertRaises(sqlite3.IntegrityError):
            self.insert_account(
                principal_id=OWNER_ID, username="owner", revision=0
            )

        self.insert_account(principal_id=OWNER_ID, username="owner")
        self.assertIsNotNone(self.fetch_account(OWNER_ID))

    def test_identity_and_username_are_immutable(self) -> None:
        self.insert_account(principal_id=OWNER_ID, username="owner")
        self.insert_account(principal_id=MEMBER_ID, username="alice")

        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute(
                "UPDATE accounts SET principal_id = ?, revision = revision + 1 "
                "WHERE principal_id = ?",
                (member_id(9), MEMBER_ID),
            )

        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute(
                "UPDATE accounts SET username = ?, revision = revision + 1 "
                "WHERE principal_id = ?",
                ("bob", MEMBER_ID),
            )

        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute(
                "UPDATE accounts SET principal_id = ?, revision = revision + 1 "
                "WHERE principal_id = ?",
                (MEMBER_ID, OWNER_ID),
            )

        self.assertEqual(
            self.fetch_account(MEMBER_ID),
            (MEMBER_ID, "alice", "Test User", PHC_A, 1, 0, 1),
        )
        self.assertEqual(
            self.fetch_account(OWNER_ID),
            (OWNER_ID, "owner", "Test User", PHC_A, 1, 0, 1),
        )

    def test_revision_advances_exactly_once_and_blocks_stale_writes(self) -> None:
        self.insert_account(principal_id=MEMBER_ID, username="alice")

        for attempted_revision in (1, 3, 0):
            with self.subTest(attempted_revision=attempted_revision):
                with self.assertRaises(sqlite3.IntegrityError):
                    self.conn.execute(
                        "UPDATE accounts SET enabled = 0, revision = ? "
                        "WHERE principal_id = ?",
                        (attempted_revision, MEMBER_ID),
                    )

        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute(
                "UPDATE accounts SET display_name = 'Changed' "
                "WHERE principal_id = ?",
                (MEMBER_ID,),
            )

        self.assertEqual(self.fetch_account(MEMBER_ID)[4:], (1, 0, 1))

        cursor = self.conn.execute(
            "UPDATE accounts SET enabled = 0, revision = revision + 1 "
            "WHERE principal_id = ?",
            (MEMBER_ID,),
        )
        self.assertEqual(cursor.rowcount, 1)
        self.assertEqual(self.fetch_account(MEMBER_ID)[4:], (0, 0, 2))

        # A stale optimistic update against revision 1 must affect no rows.
        cursor = self.conn.execute(
            "UPDATE accounts SET enabled = 1, revision = revision + 1 "
            "WHERE principal_id = ? AND revision = ?",
            (MEMBER_ID, 1),
        )
        self.assertEqual(cursor.rowcount, 0)
        self.assertEqual(self.fetch_account(MEMBER_ID)[4:], (0, 0, 2))

        # A stale write blindly supplying the next revision (2) is rejected.
        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute(
                "UPDATE accounts SET enabled = 1, revision = 2 "
                "WHERE principal_id = ?",
                (MEMBER_ID,),
            )
        self.assertEqual(self.fetch_account(MEMBER_ID)[4:], (0, 0, 2))

        cursor = self.conn.execute(
            "UPDATE accounts SET enabled = 1, revision = revision + 1 "
            "WHERE principal_id = ?",
            (MEMBER_ID,),
        )
        self.assertEqual(cursor.rowcount, 1)
        self.assertEqual(self.fetch_account(MEMBER_ID)[4:], (1, 0, 3))

    def test_member_enable_disable_and_password_change_updates(self) -> None:
        self.insert_account(
            principal_id=MEMBER_ID,
            username="alice",
            display_name="Alice",
            enabled=0,
        )

        self.conn.execute(
            "UPDATE accounts SET enabled = 1, revision = revision + 1 "
            "WHERE principal_id = ?",
            (MEMBER_ID,),
        )
        self.assertEqual(self.fetch_account(MEMBER_ID)[4:], (1, 0, 2))

        self.conn.execute(
            "UPDATE accounts SET enabled = 0, revision = revision + 1 "
            "WHERE principal_id = ?",
            (MEMBER_ID,),
        )
        self.assertEqual(self.fetch_account(MEMBER_ID)[4:], (0, 0, 3))

        # Reset assigns a temporary password and increments revision once.
        self.conn.execute(
            "UPDATE accounts SET password_phc = ?, must_change = 1, "
            "revision = revision + 1 WHERE principal_id = ?",
            (PHC_B, MEMBER_ID),
        )
        row = self.fetch_account(MEMBER_ID)
        self.assertEqual(row[3], PHC_B)
        self.assertEqual(row[4:], (0, 1, 4))

        self.conn.execute(
            "UPDATE accounts SET must_change = 0, revision = revision + 1 "
            "WHERE principal_id = ?",
            (MEMBER_ID,),
        )
        self.assertEqual(self.fetch_account(MEMBER_ID)[4:], (0, 0, 5))

        self.conn.execute(
            "UPDATE accounts SET password_phc = ?, revision = revision + 1 "
            "WHERE principal_id = ?",
            (PHC_A, MEMBER_ID),
        )
        row = self.fetch_account(MEMBER_ID)
        self.assertEqual(row[3], PHC_A)
        self.assertEqual(row[4:], (0, 0, 6))

    def test_owner_cannot_be_disabled_deleted_or_use_temporary_password(self) -> None:
        self.insert_account(
            principal_id=OWNER_ID,
            username="owner",
            display_name="Owner",
        )

        rejected_statements = (
            (
                "UPDATE accounts SET enabled = 0, revision = revision + 1 "
                "WHERE principal_id = ?",
                (OWNER_ID,),
            ),
            (
                "UPDATE accounts SET must_change = 1, revision = revision + 1 "
                "WHERE principal_id = ?",
                (OWNER_ID,),
            ),
            (
                "UPDATE accounts SET enabled = 0, must_change = 1, "
                "revision = revision + 1 WHERE principal_id = ?",
                (OWNER_ID,),
            ),
            (
                "UPDATE accounts SET password_phc = ?, must_change = 1, "
                "revision = revision + 1 WHERE principal_id = ?",
                (PHC_B, OWNER_ID),
            ),
            (
                "DELETE FROM accounts WHERE principal_id = ?",
                (OWNER_ID,),
            ),
        )
        for sql, parameters in rejected_statements:
            with self.subTest(sql=sql):
                with self.assertRaises(sqlite3.IntegrityError):
                    self.conn.execute(sql, parameters)

        self.assertEqual(
            self.fetch_account(OWNER_ID),
            (OWNER_ID, "owner", "Owner", PHC_A, 1, 0, 1),
        )

        # The owner may change its password while staying enabled and non-temporary.
        self.conn.execute(
            "UPDATE accounts SET password_phc = ?, revision = revision + 1 "
            "WHERE principal_id = ?",
            (PHC_B, OWNER_ID),
        )
        self.assertEqual(
            self.fetch_account(OWNER_ID),
            (OWNER_ID, "owner", "Owner", PHC_B, 1, 0, 2),
        )

        # Owner guards still hold after revision advances, and revision is required.
        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute(
                "UPDATE accounts SET enabled = 0, revision = revision + 1 "
                "WHERE principal_id = ?",
                (OWNER_ID,),
            )
        with self.assertRaises(sqlite3.IntegrityError):
            self.conn.execute(
                "UPDATE accounts SET password_phc = ? WHERE principal_id = ?",
                (PHC_A, OWNER_ID),
            )
        self.assertEqual(
            self.fetch_account(OWNER_ID),
            (OWNER_ID, "owner", "Owner", PHC_B, 1, 0, 2),
        )

    def test_member_can_be_deleted(self) -> None:
        self.insert_account(principal_id=MEMBER_ID, username="alice")
        cursor = self.conn.execute(
            "DELETE FROM accounts WHERE principal_id = ?", (MEMBER_ID,)
        )
        self.assertEqual(cursor.rowcount, 1)
        self.assertIsNone(self.fetch_account(MEMBER_ID))


if __name__ == "__main__":
    unittest.main(verbosity=2)
