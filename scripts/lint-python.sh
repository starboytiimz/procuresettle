#!/usr/bin/env bash

set -euo pipefail

ruff check scripts/ tests/
ruff format --check scripts/ tests/
