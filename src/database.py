#!/usr/bin/env python3
"""
数据库入口：根据 conf/config.yml 中 database.type 选择 PostgreSQL 或 Oracle 实现。
"""

from config import get_db_type

_kind = (get_db_type() or "pg").strip().lower()
if _kind == "oracle":
    from database_oracle import GarminDatabase
else:
    from database_pg import GarminDatabase

__all__ = ["GarminDatabase"]
