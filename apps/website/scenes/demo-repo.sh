#!/bin/sh
# The demo repository scenes run in: a small made-up shop, acme's
# storefront, with a commit and a test suite that runs on plain Python,
# and beside it discount.patch: the change a scene's cook applies. Git's
# identity comes from the recorder's scratch config.
set -eu
repo=$1
mkdir -p "$repo/storefront" "$repo/tests"
cd "$repo"
git init -q
cat > storefront/__init__.py <<'PY'
PY
cat > storefront/cart.py <<'PY'
"""A shopping cart: lines of a SKU, a unit price in cents and a quantity."""


def total(lines):
    """The cart's total in cents."""
    return sum(price * qty for _sku, price, qty in lines)
PY
cat > tests/__init__.py <<'PY'
PY
cat > tests/test_cart.py <<'PY'
import unittest

from storefront.cart import total


class Total(unittest.TestCase):
    def test_sums_each_line(self):
        self.assertEqual(total([("mug", 1200, 2), ("tea", 850, 1)]), 3250)

    def test_an_empty_cart_is_free(self):
        self.assertEqual(total([]), 0)
PY
printf '# acme storefront\n\nThe shop behind acme.example.\n' > README.md
# The scene's agents write in English, whatever their own settings say.
printf '# acme storefront\n\nWrite in English: replies, commits and notes.\n' > AGENTS.md
git add -A
git commit -qm "feat(cart): total a cart's lines"

# The cook's change: discount codes, with their tests.
cat >> storefront/cart.py <<'PY'


def discounted(cents, percent):
    """`cents` less `percent` percent, rounded down to the cent."""
    if not 0 <= percent <= 100:
        raise ValueError(f"a discount of {percent}% is out of range")
    return cents * (100 - percent) // 100
PY
cat >> tests/test_cart.py <<'PY'


class Discounted(unittest.TestCase):
    def test_takes_the_percent_off(self):
        from storefront.cart import discounted

        self.assertEqual(discounted(3250, 10), 2925)

    def test_refuses_more_than_all_of_it(self):
        from storefront.cart import discounted

        with self.assertRaises(ValueError):
            discounted(3250, 120)
PY
git diff > ../discount.patch
git checkout -q .
