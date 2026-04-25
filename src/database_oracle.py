#!/usr/bin/env python3
"""
Oracle 数据库实现（佳明健康数据存储）。
支持 Oracle Cloud 自治数据库（ADB）：通过 wallet_path + dsn（TNS 别名或描述串）连接。
"""

import logging
from datetime import date, datetime, timezone

import oracledb

from config import get_db_config

logger = logging.getLogger(__name__)

def _to_date(val):
    if val is None:
        return None
    if isinstance(val, date) and not isinstance(val, datetime):
        return val
    if isinstance(val, datetime):
        return val.date()
    if isinstance(val, str):
        return datetime.strptime(val[:10], "%Y-%m-%d").date()
    return val


class GarminDatabase:
    """佳明数据库操作类（Oracle）"""

    def __init__(self):
        db_cfg = get_db_config()
        self._user = db_cfg.get("user")
        self._password = db_cfg.get("password")
        self._wallet = (db_cfg.get("wallet_path") or db_cfg.get("wallet_dir") or "").strip()
        self._wallet_pw = db_cfg.get("wallet_password")
        self._dsn = self._resolve_dsn(db_cfg)
        self._conn = None

    @staticmethod
    def _resolve_dsn(cfg):
        dsn = (cfg.get("dsn") or "").strip()
        if dsn:
            return dsn
        host = cfg.get("host")
        port = int(cfg.get("port") or 1521)
        service = (cfg.get("service_name") or cfg.get("db") or "").strip()
        if not host or not service:
            raise ValueError(
                "Oracle 连接需配置 database.dsn（推荐 ADB 钱包目录下 TNS 别名），"
                "或同时配置 host、port 与 service_name（或 db 作为服务名）"
            )
        return oracledb.makedsn(host, port, service_name=service)

    def _connect_kwargs(self):
        kw = dict(user=self._user, password=self._password, dsn=self._dsn)
        if self._wallet:
            kw["config_dir"] = self._wallet
            kw["wallet_location"] = self._wallet
            if self._wallet_pw not in (None, ""):
                kw["wallet_password"] = str(self._wallet_pw)
        return kw

    def _get_conn(self):
        if self._conn is None:
            self._conn = oracledb.connect(**self._connect_kwargs())
        return self._conn

    def close(self):
        if self._conn is not None:
            try:
                self._conn.close()
            except Exception:
                pass
            self._conn = None

    @staticmethod
    def _ts_to_dt(ts_ms):
        if ts_ms is None:
            return None
        return datetime.fromtimestamp(ts_ms / 1000, tz=timezone.utc)

    def _executemany_skip_dup(self, sql, rows, page_size=500):
        if not rows:
            return
        conn = self._get_conn()
        for i in range(0, len(rows), page_size):
            chunk = rows[i : i + page_size]
            with conn.cursor() as cur:
                cur.executemany(sql, chunk, batcherrors=True)
                for err in cur.getbatcherrors():
                    msg = getattr(err, "message", None) or str(err)
                    if "ORA-00001" not in msg:
                        off = getattr(err, "offset", None)
                        logger.error("Oracle batch 错误: %s (offset=%s)", msg, off)
                        if isinstance(err, BaseException):
                            raise err
                        raise RuntimeError(msg)
            conn.commit()

    # ==================== 活动汇总 ====================

    def upsert_activity(self, data: dict):
        d = dict(data)
        sql = """
            MERGE INTO garmin_activity t
            USING (SELECT
                :activityid AS activityid, :activityname AS activityname, :activitytype AS activitytype,
                :sporttype AS sporttype, :starttime AS starttime, :endtime AS endtime,
                :duration AS duration, :distance AS distance, :calories AS calories,
                :avghr AS avghr, :maxhr AS maxhr, :avgspeed AS avgspeed, :maxspeed AS maxspeed,
                :avgcadence AS avgcadence, :maxcadence AS maxcadence,
                :elevationgain AS elevationgain, :elevationloss AS elevationloss,
                :startlat AS startlat, :startlng AS startlng, :endlat AS endlat, :endlng AS endlng,
                :trainingeffect AS trainingeffect, :anaerobiceffect AS anaerobiceffect,
                :avgpower AS avgpower, :maxpower AS maxpower, :vo2max AS vo2max, :rawjson AS rawjson
            FROM dual) s
            ON (t.activityid = s.activityid)
            WHEN MATCHED THEN UPDATE SET
                t.activityname = s.activityname, t.duration = s.duration, t.distance = s.distance,
                t.calories = s.calories, t.avghr = s.avghr, t.maxhr = s.maxhr,
                t.avgspeed = s.avgspeed, t.maxspeed = s.maxspeed, t.rawjson = s.rawjson
            WHEN NOT MATCHED THEN INSERT (
                activityid, activityname, activitytype, sporttype, starttime, endtime, duration, distance, calories,
                avghr, maxhr, avgspeed, maxspeed, avgcadence, maxcadence,
                elevationgain, elevationloss, startlat, startlng, endlat, endlng,
                trainingeffect, anaerobiceffect, avgpower, maxpower, vo2max, rawjson
            ) VALUES (
                s.activityid, s.activityname, s.activitytype, s.sporttype, s.starttime, s.endtime,
                s.duration, s.distance, s.calories, s.avghr, s.maxhr, s.avgspeed, s.maxspeed,
                s.avgcadence, s.maxcadence, s.elevationgain, s.elevationloss,
                s.startlat, s.startlng, s.endlat, s.endlng, s.trainingeffect, s.anaerobiceffect,
                s.avgpower, s.maxpower, s.vo2max, s.rawjson
            )
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, d)
            conn.commit()
        except Exception as e:
            conn.rollback()
            logger.error(f"活动汇总写入失败: {e}")
            raise

    def batch_upsert_activity_details(self, activity_id: str, points: list):
        if not points:
            return
        sql = """
            INSERT INTO garmin_activity_detail
                (activityid, pointtime, latitude, longitude, elevation,
                 heartrate, speed, cadence, power, temperature, distance)
            VALUES (:1, :2, :3, :4, :5, :6, :7, :8, :9, :10, :11)
        """
        values = []
        for p in points:
            pt = p.get("pointtime")
            if pt is None:
                continue
            values.append(
                (
                    activity_id,
                    pt,
                    p.get("latitude"),
                    p.get("longitude"),
                    p.get("elevation"),
                    p.get("heartrate"),
                    p.get("speed"),
                    p.get("cadence"),
                    p.get("power"),
                    p.get("temperature"),
                    p.get("distance"),
                )
            )
        if not values:
            return
        try:
            self._executemany_skip_dup(sql, values)
            logger.info(f"活动 {activity_id} 写入 {len(values)} 个轨迹点")
        except Exception as e:
            logger.error(f"活动详情写入失败 {activity_id}: {e}")
            raise

    def upsert_sleep(self, data: dict):
        d = dict(data)
        d["sleepdate"] = _to_date(d.get("sleepdate"))
        sql = """
            MERGE INTO garmin_sleep t
            USING (SELECT
                :sleepdate AS sleepdate, :sleepstart AS sleepstart, :sleepend AS sleepend,
                :totalsleep AS totalsleep, :deepsleep AS deepsleep, :lightsleep AS lightsleep,
                :remsleep AS remsleep, :awaketime AS awaketime, :sleepscore AS sleepscore,
                :sleepquality AS sleepquality, :restlesscount AS restlesscount,
                :avgspo2 AS avgspo2, :lowspo2 AS lowspo2, :highspo2 AS highspo2,
                :avgrespiration AS avgrespiration, :rawjson AS rawjson
            FROM dual) s
            ON (t.sleepdate = s.sleepdate)
            WHEN MATCHED THEN UPDATE SET
                t.sleepstart = s.sleepstart, t.sleepend = s.sleepend, t.totalsleep = s.totalsleep,
                t.deepsleep = s.deepsleep, t.lightsleep = s.lightsleep, t.remsleep = s.remsleep,
                t.awaketime = s.awaketime, t.sleepscore = s.sleepscore, t.rawjson = s.rawjson
            WHEN NOT MATCHED THEN INSERT (
                sleepdate, sleepstart, sleepend, totalsleep, deepsleep, lightsleep, remsleep, awaketime,
                sleepscore, sleepquality, restlesscount, avgspo2, lowspo2, highspo2, avgrespiration, rawjson
            ) VALUES (
                s.sleepdate, s.sleepstart, s.sleepend, s.totalsleep, s.deepsleep, s.lightsleep, s.remsleep,
                s.awaketime, s.sleepscore, s.sleepquality, s.restlesscount,
                s.avgspo2, s.lowspo2, s.highspo2, s.avgrespiration, s.rawjson
            )
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, d)
            conn.commit()
        except Exception as e:
            conn.rollback()
            logger.error(f"睡眠数据写入失败: {e}")
            raise

    def batch_upsert_sleep_details(self, sleep_date: str, levels: list):
        if not levels:
            return
        sd = _to_date(sleep_date)
        sql = """
            INSERT INTO garmin_sleep_detail (sleepdate, starttime, endtime, activitylevel)
            VALUES (:1, :2, :3, :4)
        """
        values = []
        for lv in levels:
            start = lv.get("startGMT")
            end = lv.get("endGMT")
            al = lv.get("activityLevel")
            if start is None or al is None:
                continue
            values.append((sd, start, end, al))
        if not values:
            return
        try:
            self._executemany_skip_dup(sql, values)
            logger.info(f"睡眠明细 {sleep_date} 写入 {len(values)} 条")
        except Exception as e:
            logger.error(f"睡眠明细写入失败 {sleep_date}: {e}")
            raise

    def upsert_heartrate(self, data: dict):
        d = dict(data)
        d["hrdate"] = _to_date(d.get("hrdate"))
        sql = """
            MERGE INTO garmin_heartrate t
            USING (SELECT :hrdate AS hrdate, :restinghr AS restinghr, :maxhr AS maxhr, :minhr AS minhr, :rawjson AS rawjson FROM dual) s
            ON (t.hrdate = s.hrdate)
            WHEN MATCHED THEN UPDATE SET
                t.restinghr = s.restinghr, t.maxhr = s.maxhr, t.minhr = s.minhr, t.rawjson = s.rawjson
            WHEN NOT MATCHED THEN INSERT (hrdate, restinghr, maxhr, minhr, rawjson)
            VALUES (s.hrdate, s.restinghr, s.maxhr, s.minhr, s.rawjson)
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, d)
            conn.commit()
        except Exception as e:
            conn.rollback()
            logger.error(f"心率汇总写入失败: {e}")
            raise

    def batch_upsert_heartrate_details(self, hr_date: str, points: list):
        if not points:
            return
        hd = _to_date(hr_date)
        sql = """
            INSERT INTO garmin_heartrate_detail (hrdate, pointtime, heartrate)
            VALUES (:1, :2, :3)
        """
        values = []
        for p in points:
            if p is None or len(p) < 2 or p[1] is None:
                continue
            pt = self._ts_to_dt(p[0])
            if pt is None:
                continue
            values.append((hd, pt, int(p[1])))
        if not values:
            return
        try:
            self._executemany_skip_dup(sql, values)
            logger.info(f"心率明细 {hr_date} 写入 {len(values)} 条")
        except Exception as e:
            logger.error(f"心率明细写入失败 {hr_date}: {e}")
            raise

    def upsert_stress(self, data: dict):
        d = dict(data)
        d["stressdate"] = _to_date(d.get("stressdate"))
        sql = """
            MERGE INTO garmin_stress t
            USING (SELECT
                :stressdate AS stressdate, :overalllevel AS overalllevel, :restduration AS restduration,
                :lowduration AS lowduration, :mediumduration AS mediumduration, :highduration AS highduration,
                :stressscore AS stressscore, :rawjson AS rawjson
            FROM dual) s
            ON (t.stressdate = s.stressdate)
            WHEN MATCHED THEN UPDATE SET
                t.overalllevel = s.overalllevel, t.rawjson = s.rawjson
            WHEN NOT MATCHED THEN INSERT (
                stressdate, overalllevel, restduration, lowduration, mediumduration, highduration, stressscore, rawjson
            ) VALUES (
                s.stressdate, s.overalllevel, s.restduration, s.lowduration, s.mediumduration, s.highduration, s.stressscore, s.rawjson
            )
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, d)
            conn.commit()
        except Exception as e:
            conn.rollback()
            logger.error(f"压力汇总写入失败: {e}")
            raise

    def batch_upsert_stress_details(self, stress_date: str, points: list):
        if not points:
            return
        dd = _to_date(stress_date)
        sql = """
            INSERT INTO garmin_stress_detail (stressdate, pointtime, stresslevel)
            VALUES (:1, :2, :3)
        """
        values = []
        for p in points:
            if p is None or len(p) < 2 or p[1] is None:
                continue
            if p[1] < 0:
                continue
            pt = self._ts_to_dt(p[0])
            if pt is None:
                continue
            values.append((dd, pt, int(p[1])))
        if not values:
            return
        try:
            self._executemany_skip_dup(sql, values)
            logger.info(f"压力明细 {stress_date} 写入 {len(values)} 条")
        except Exception as e:
            logger.error(f"压力明细写入失败 {stress_date}: {e}")
            raise

    def upsert_spo2(self, data: dict):
        d = dict(data)
        d["spo2date"] = _to_date(d.get("spo2date"))
        sql = """
            MERGE INTO garmin_spo2 t
            USING (SELECT
                :spo2date AS spo2date, :avgspo2 AS avgspo2, :lowspo2 AS lowspo2, :highspo2 AS highspo2,
                :latestspo2 AS latestspo2, :rawjson AS rawjson
            FROM dual) s
            ON (t.spo2date = s.spo2date)
            WHEN MATCHED THEN UPDATE SET
                t.avgspo2 = s.avgspo2, t.lowspo2 = s.lowspo2, t.rawjson = s.rawjson
            WHEN NOT MATCHED THEN INSERT (spo2date, avgspo2, lowspo2, highspo2, latestspo2, rawjson)
            VALUES (s.spo2date, s.avgspo2, s.lowspo2, s.highspo2, s.latestspo2, s.rawjson)
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, d)
            conn.commit()
        except Exception as e:
            conn.rollback()
            logger.error(f"血氧数据写入失败: {e}")
            raise

    def batch_upsert_spo2_details(self, spo2_date: str, data: dict):
        values = []
        sd = _to_date(spo2_date)
        hourly = data.get("spO2HourlyAverages")
        if hourly and isinstance(hourly, list):
            for p in hourly:
                if p and len(p) >= 2 and p[1] is not None:
                    pt = self._ts_to_dt(p[0])
                    if pt:
                        values.append((sd, pt, float(p[1]), "hourly"))
        continuous = data.get("continuousReadingDTOList")
        if continuous and isinstance(continuous, list):
            for p in continuous:
                ts = p.get("readingTimeGMT")
                val = p.get("spo2")
                if ts and val:
                    pt = self._ts_to_dt(ts) if isinstance(ts, (int, float)) else ts
                    values.append((sd, pt, float(val), "continuous"))
        if not values:
            return
        sql = """
            INSERT INTO garmin_spo2_detail (spo2date, pointtime, spo2value, readingsource)
            VALUES (:1, :2, :3, :4)
        """
        try:
            self._executemany_skip_dup(sql, values)
            logger.info(f"血氧明细 {spo2_date} 写入 {len(values)} 条")
        except Exception as e:
            logger.error(f"血氧明细写入失败 {spo2_date}: {e}")
            raise

    def upsert_respiration(self, data: dict):
        d = dict(data)
        d["respdate"] = _to_date(d.get("respdate"))
        sql = """
            MERGE INTO garmin_respiration t
            USING (SELECT
                :respdate AS respdate, :avgwaking AS avgwaking, :highwaking AS highwaking, :lowwaking AS lowwaking,
                :avgsleeping AS avgsleeping, :highsleeping AS highsleeping, :lowsleeping AS lowsleeping, :rawjson AS rawjson
            FROM dual) s
            ON (t.respdate = s.respdate)
            WHEN MATCHED THEN UPDATE SET
                t.avgwaking = s.avgwaking, t.avgsleeping = s.avgsleeping, t.rawjson = s.rawjson
            WHEN NOT MATCHED THEN INSERT (
                respdate, avgwaking, highwaking, lowwaking, avgsleeping, highsleeping, lowsleeping, rawjson
            ) VALUES (
                s.respdate, s.avgwaking, s.highwaking, s.lowwaking, s.avgsleeping, s.highsleeping, s.lowsleeping, s.rawjson
            )
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, d)
            conn.commit()
        except Exception as e:
            conn.rollback()
            logger.error(f"呼吸数据写入失败: {e}")
            raise

    def batch_upsert_respiration_details(self, resp_date: str, points: list):
        if not points:
            return
        rd = _to_date(resp_date)
        sql = """
            INSERT INTO garmin_respiration_detail (respdate, pointtime, respvalue)
            VALUES (:1, :2, :3)
        """
        values = []
        for p in points:
            if p is None or len(p) < 2 or p[1] is None:
                continue
            pt = self._ts_to_dt(p[0])
            if pt is None:
                continue
            values.append((rd, pt, float(p[1])))
        if not values:
            return
        try:
            self._executemany_skip_dup(sql, values)
            logger.info(f"呼吸明细 {resp_date} 写入 {len(values)} 条")
        except Exception as e:
            logger.error(f"呼吸明细写入失败 {resp_date}: {e}")
            raise

    def upsert_hrv(self, data: dict):
        d = dict(data)
        d["hrvdate"] = _to_date(d.get("hrvdate"))
        sql = """
            MERGE INTO garmin_hrv t
            USING (SELECT
                :hrvdate AS hrvdate, :weeklyavg AS weeklyavg, :lastnightavg AS lastnightavg, :lastnight5minhigh AS lastnight5minhigh,
                :baselinelowupper AS baselinelowupper, :baselinebalancedlow AS baselinebalancedlow,
                :baselinebalancedupper AS baselinebalancedupper, :hrvstatus AS hrvstatus, :rawjson AS rawjson
            FROM dual) s
            ON (t.hrvdate = s.hrvdate)
            WHEN MATCHED THEN UPDATE SET
                t.weeklyavg = s.weeklyavg, t.lastnightavg = s.lastnightavg, t.rawjson = s.rawjson
            WHEN NOT MATCHED THEN INSERT (
                hrvdate, weeklyavg, lastnightavg, lastnight5minhigh,
                baselinelowupper, baselinebalancedlow, baselinebalancedupper, hrvstatus, rawjson
            ) VALUES (
                s.hrvdate, s.weeklyavg, s.lastnightavg, s.lastnight5minhigh,
                s.baselinelowupper, s.baselinebalancedlow, s.baselinebalancedupper, s.hrvstatus, s.rawjson
            )
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, d)
            conn.commit()
        except Exception as e:
            conn.rollback()
            logger.error(f"HRV数据写入失败: {e}")
            raise

    def activity_exists(self, activity_id: str) -> bool:
        sql = "SELECT 1 FROM garmin_activity WHERE activityid = :aid"
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, {"aid": activity_id})
                return cur.fetchone() is not None
        except Exception:
            return False

    def upsert_sync(self, datasource: str, datatype: str, datadate: str,
                    dataid: str = None, status: int = 1, errmsg: str = None):
        params = {
            "datasource": datasource,
            "datatype": datatype,
            "datadate": _to_date(datadate),
            "dataid": dataid,
            "syncstatus": status,
            "errmessage": errmsg,
        }
        sql = """
            MERGE INTO garmin_sync t
            USING (SELECT
                :datasource AS datasource, :datatype AS datatype, :datadate AS datadate,
                :dataid AS dataid, :syncstatus AS syncstatus, :errmessage AS errmessage
            FROM dual) s
            ON (t.datasource = s.datasource AND t.datatype = s.datatype AND t.datadate = s.datadate)
            WHEN MATCHED THEN UPDATE SET
                t.dataid = s.dataid, t.syncstatus = s.syncstatus, t.errmessage = s.errmessage
            WHEN NOT MATCHED THEN INSERT (datasource, datatype, datadate, dataid, syncstatus, errmessage)
            VALUES (s.datasource, s.datatype, s.datadate, s.dataid, s.syncstatus, s.errmessage)
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, params)
            conn.commit()
        except Exception as e:
            conn.rollback()
            logger.error(f"同步记录写入失败: {e}")
            raise

    def is_synced(self, datasource: str, datatype: str, datadate: str) -> bool:
        sql = """
            SELECT 1 FROM garmin_sync
            WHERE datasource = :ds AND datatype = :dt AND datadate = :dd AND syncstatus = 1
        """
        conn = self._get_conn()
        try:
            with conn.cursor() as cur:
                cur.execute(sql, {
                    "ds": datasource,
                    "dt": datatype,
                    "dd": _to_date(datadate),
                })
                return cur.fetchone() is not None
        except Exception:
            return False
