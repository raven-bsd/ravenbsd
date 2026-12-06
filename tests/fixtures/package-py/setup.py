# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""K600-PY-BUILDER install fixture: a pure-Python package with one module and one
console script. The shared `py` builder must install it under the staged target
python3 dependency's site-packages."""

from setuptools import setup

setup(
    name="py-fixture",
    version="1.0.0",
    packages=["py_fixture"],
    entry_points={"console_scripts": ["py-fixture=py_fixture:main"]},
)
