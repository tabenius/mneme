"""Fuzzy ranking regressions on synthetic text."""
import runpy
import unittest
from pathlib import Path

evaluator = runpy.run_path(
    str(Path(__file__).resolve().parents[1] / "scripts/evaluate-retrieval.py")
)


class FuzzyTests(unittest.TestCase):
    def test_exact_distance_recovers_substitution_without_shared_trigrams(self):
        docs = [
            {"doc_id": "b", "text": "abxd"},
            {"doc_id": "a", "text": "abzd"},
            {"doc_id": "c", "text": "acbd"},
            {"doc_id": "d", "text": "abcd"},
            {"doc_id": "e", "text": "abcde"},
            {"doc_id": "f", "text": "abc"},
        ]
        rank = evaluator["fuzzy_rankers"](docs)
        first = rank("abcd")
        self.assertEqual(first["levenshtein_edit1"], ["d", "a", "b", "e"])
        self.assertEqual(first["trigram_edit1"], ["d", "e"])
        self.assertEqual(rank("abcd"), first)
        self.assertEqual(evaluator["fuzzy_rankers"](list(reversed(docs)))("abcd"), first)

    def test_distance_one_is_symmetric_and_counts_unicode_characters(self):
        one_edit = evaluator["one_edit_apart"]
        for left, right in (("åker", "aker"), ("åker", "båker"), ("åker", "åkers")):
            self.assertTrue(one_edit(left, right))
            self.assertTrue(one_edit(right, left))
        for right in ("åker", "åkrae", "åk re", "åkre"):
            self.assertFalse(one_edit("åker", right))
