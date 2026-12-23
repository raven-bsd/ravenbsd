# SPDX-License-Identifier: BSD-3-Clause
"""Unit tests for the lib80211 station policy compiler."""
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "addons/drivers/rump"))
import regdomain


class StationPolicy(unittest.TestCase):
    def test_world_uses_donor_limits_and_every_supported_domain(self):
        _, domains = regdomain.station_rules(regdomain.read_donor(sys.argv_donor))
        data = regdomain.read_world(sys.argv_donor.parent / "linux-rpi")
        world = regdomain.world_rules(data, domains)
        self.assertEqual(set(world), set(range(2412, 2463, 5)))
        self.assertTrue(all(0 < dbm <= 20 - 6 for dbm in world.values()))
        domains["fcc"][2412] = 8
        del domains["etsi"][2437]
        changed = regdomain.world_rules(data, domains)
        self.assertEqual(changed[2412], 8)
        self.assertNotIn(2437, changed)
        with self.assertRaises(ValueError):
            regdomain.world_rules(data.replace(b"40, 6, 20, 0)", b"40, 6, 20, NL80211_RRF_NO_IR)"), domains)
        with self.assertRaises(ValueError):
            regdomain.world_rules(data.replace(b'"00"', b'"99"'), domains)

    def test_explicit_mappings_and_restrictions(self):
        data = regdomain.read_donor(sys.argv_donor)
        countries, domains = regdomain.station_rules(data)
        self.assertNotIn("00", countries)
        self.assertNotIn("ZZ", countries)
        self.assertNotIn("AL", countries)  # rd=none
        self.assertEqual(domains[countries["US"]][2412], 30)
        self.assertNotIn(2472, domains[countries["US"]])
        self.assertNotIn(5825, domains[countries["US"]])  # passive
        self.assertIn(2412, domains[countries["DE"]])
        self.assertNotIn(5260, domains[countries["DE"]])
        self.assertNotIn(2412, regdomain.station_rules(
            data.replace(b"IEEE80211_CHAN_G</flags>", b"UNSUPPORTED</flags>")
        )[1].get(countries["US"], {}))

    def test_conflicting_mapping_fails_closed(self):
        with self.assertRaises(ValueError):
            regdomain.station_rules(regdomain.read_donor(sys.argv_donor).replace(
                b'<country id="DE">', b'<country id="US">'))


if __name__ == "__main__":
    sys.argv_donor = pathlib.Path(sys.argv.pop())
    unittest.main()
