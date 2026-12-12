"""SF_COVERAGE probe list (pre-registered, see docs/SF_COVERAGE.md).

Each probe: (id, group, kore_sql, duck_sql_or_None).  `kore_sql` is written in the Snowflake dialect and is what
KORE runs.  `duck_sql` is the DuckDB 1.4.3 translation used by the oracle when DuckDB's spelling or semantics
differ from Snowflake (None = run kore_sql unchanged).  MERGE probes are scripts: (id, group, [setup...], final,
duck_setup_or_None, duck_final_or_None).
"""

P = []
def p(i, g, sql, duck=None): P.append((i, g, " ".join(sql.split()), " ".join(duck.split()) if duck else None))

# 13 lookups on the order fact; used by several probes
CHAIN = """from orders o
left join cust c on c.cust_code = upper(trim(o.cust_code))
left join prod p on p.prod_id = o.prod_id
left join cat ct on ct.cat_id = p.cat_id
left join store s on s.store_id = o.store_id
left join region r on r.region_cd = s.region_cd
left join channel ch on ch.channel_cd = o.channel_cd
left join status_map sm on sm.status = o.status
left join promo pr on pr.promo_cd = o.promo_cd
left join currency cu on cu.cur_cd = o.cur_cd
left join paymeth pm on pm.pay_cd = o.pay_cd
left join rep rp on rp.rep_id = o.rep_id
left join mgr m on m.mgr_id = rp.mgr_id"""

# ---------------- J: joins ----------------
p("J01", "join", f"""select o.order_id, c.cust_name, p.prod_name, ct.cat_name, s.store_name, r.region_name, ch.channel_name,
  sm.status_label, pr.promo_name, cu.rate, pm.pay_name, rp.rep_name, m.mgr_name {CHAIN} order by o.order_id""")
p("J02", "join", """select count(*), sum(o.amount) from orders o
  join cust c on c.cust_code = upper(trim(o.cust_code)) join prod p on p.prod_id = o.prod_id
  join cat ct on ct.cat_id = p.cat_id join store s on s.store_id = o.store_id join region r on r.region_cd = s.region_cd""")
p("J03", "join", """select o.order_id, cr.quota from orders o
  left join cust_region cr on cr.cust_code = upper(trim(o.cust_code)) and cr.region_cd = o.region_cd order by o.order_id""")
p("J04", "join", """select o.order_id, c.cust_name from orders o
  left join cust c on lower(trim(o.cust_code)) = lower(c.cust_code) order by o.order_id""")
p("J05", "join", """select o.order_id, rc.label from orders o
  left join region_channel rc on rc.rc_key = concat(o.region_cd, '-', o.channel_cd) order by o.order_id""",
  """select o.order_id, rc.label from orders o
  left join region_channel rc on rc.rc_key = o.region_cd || '-' || o.channel_cd order by o.order_id""")
p("J06", "join", """select o.order_id, sm.status_label from orders o
  left join status_map sm on sm.status = case when o.status is null then 'OPEN' else o.status end order by o.order_id""")
p("J07", "join", """select o.order_id, rc.label from orders o
  join region_channel rc on rc.rc_key = o.region_cd || '-' || o.channel_cd order by o.order_id""")
p("J08", "join", """select o.order_id from orders o
  where not exists (select 1 from returns r where r.order_id = o.order_id) order by o.order_id""")
p("J09", "join", """select o.order_id from orders o left join returns r on r.order_id = o.order_id
  where r.order_id is null order by o.order_id""")
p("J10", "join", """select o.order_id from orders o
  where exists (select 1 from returns r where r.order_id = o.order_id) order by o.order_id""")
p("J11", "join", """select o.order_id from orders o
  where not exists (select 1 from returns r where r.order_id = o.order_id and r.ret_qty > 1) order by o.order_id""")
p("J12", "join", """select o.order_id, nvl((select sum(r.ret_qty) from returns r where r.order_id = o.order_id), 0) as rq
  from orders o order by o.order_id""",
  """select o.order_id, coalesce((select sum(r.ret_qty) from returns r where r.order_id = o.order_id), 0) as rq
  from orders o order by o.order_id""")
p("J13", "join", """select o.order_id, nvl((select max(ph.price) from price_hist ph where ph.prod_id = o.prod_id
  and ph.eff_dt <= o.order_dt), p.list_price) as px from orders o left join prod p on p.prod_id = o.prod_id order by o.order_id""",
  """select o.order_id, coalesce((select max(ph.price) from price_hist ph where ph.prod_id = o.prod_id
  and ph.eff_dt <= o.order_dt), p.list_price) as px from orders o left join prod p on p.prod_id = o.prod_id order by o.order_id""")
p("J14", "join", """select o.order_id, case when o.prod_id is not null then (select ph.price from price_hist ph
  where ph.prod_id = o.prod_id and ph.eff_dt <= o.order_dt order by ph.eff_dt desc limit 1) else -1 end as px
  from orders o order by o.order_id""")
p("J15", "join", """select o.order_id, c.cust_name from orders o
  left join cust c on c.cust_code = upper(trim(o.cust_code)) and c.segment = 'RETAIL' order by o.order_id""")
p("J16", "join", """select o.order_id, c.cust_name from orders o join cust c on c.cust_code = upper(trim(o.cust_code))
  and o.order_dt between c.eff_from and nvl(c.eff_to, '2099-12-31'::date) order by o.order_id""",
  """select o.order_id, c.cust_name from orders o join cust c on c.cust_code = upper(trim(o.cust_code))
  and o.order_dt between c.eff_from and coalesce(c.eff_to, '2099-12-31'::date) order by o.order_id""")
p("J17", "join", """select a.rep_name, b.rep_name as boss from rep a left join rep b on b.rep_id = a.mgr_id order by a.rep_id""")
p("J18", "join", """select s.store_name, x.n, x.amt from store s
  join (select store_id, count(*) as n, sum(amount) as amt from orders group by store_id) x on x.store_id = s.store_id
  order by s.store_id""")
p("J19", "join", """with t as (select upper(trim(cust_code)) as cc, sum(amount) as amt from orders group by 1)
  select c.cust_name, t.amt from cust c left join t on t.cc = c.cust_code order by c.cust_code""")
p("J20", "join", """select count(*), count(p.prod_id), count(ct.cat_id) from orders o
  left join prod p on p.prod_id = o.prod_id left join cat ct on ct.cat_id = p.cat_id""")
p("J21", "join", """select r.region_name, ch.channel_name, count(*) as n, sum(o.amount) as amt from orders o
  left join store s on s.store_id = o.store_id left join region r on r.region_cd = s.region_cd
  left join channel ch on ch.channel_cd = o.channel_cd group by r.region_name, ch.channel_name""")
p("J22", "join", """select o.order_id from orders o where o.prod_id in (select prod_id from prod where cat_id = 2) order by 1""")
p("J23", "join", """select count(*) from orders o where o.store_id not in (select store_id from store where region_cd = 'N')""")
p("J24", "join", """select o.order_id, p.prod_name from orders o left join prod p on p.prod_code = 'P' || o.prod_id order by o.order_id""",
  """select o.order_id, p.prod_name from orders o left join prod p on p.prod_code = 'P' || cast(o.prod_id as varchar) order by o.order_id""")
p("J25", "join", """select o.order_id from orders o where (select count(*) from returns r where r.order_id = o.order_id) = 0
  and o.qty > 8 order by 1""")
p("J26", "join", """select o.order_id, coalesce(c.cust_name, p.prod_name, 'UNKNOWN') as nm from orders o
  left join cust c on c.cust_code = o.cust_code left join prod p on p.prod_id = o.prod_id order by o.order_id""")
p("J27", "join", f"""select count(*), count(distinct c.cust_code), sum(nvl(cu.rate, 1) * nvl(o.amount, 0)), count(m.mgr_name), count(r.region_name)
  {CHAIN} left join cust_region cr on cr.cust_code = c.cust_code and cr.region_cd = o.region_cd
  left join region_channel rc on rc.rc_key = o.region_cd || '-' || o.channel_cd""",
  f"""select count(*), count(distinct c.cust_code), sum(coalesce(cu.rate, 1) * coalesce(o.amount, 0)), count(m.mgr_name), count(r.region_name)
  {CHAIN} left join cust_region cr on cr.cust_code = c.cust_code and cr.region_cd = o.region_cd
  left join region_channel rc on rc.rc_key = o.region_cd || '-' || o.channel_cd""")
p("J28", "join", """select o.order_id, case when exists (select 1 from returns r where r.order_id = o.order_id) then 'Y' else 'N' end as has_ret
  from orders o order by o.order_id""")
p("J29", "join", """select o.order_id, s.store_name, r.region_name from orders o
  inner join store s on s.store_id = o.store_id inner join region r on r.region_cd = s.region_cd
  where o.amount > 500 order by o.order_id""")
p("J30", "join", """select c.cust_code, count(o.order_id) from cust c left join orders o on upper(trim(o.cust_code)) = c.cust_code
  and o.status = 'SHIPPED' group by c.cust_code order by c.cust_code""")

# ---------------- N: NULL functions ----------------
p("N01", "nullfn", "select order_id, nvl(qty, 0) from orders order by order_id", "select order_id, coalesce(qty, 0) from orders order by order_id")
p("N02", "nullfn", "select order_id, nvl(cust_code, 'NA') from orders order by order_id", "select order_id, coalesce(cust_code, 'NA') from orders order by order_id")
p("N03", "nullfn", "select order_id, coalesce(ship_dt, order_dt) from orders order by order_id")
p("N04", "nullfn", "select store_id, sum(ifnull(amount, 0)) from orders group by store_id")
p("N05", "nullfn", "select order_id, nullif(status, 'OPEN') from orders order by order_id")
p("N06", "nullfn", "select order_id, amount / nullif(qty, 0) from orders order by order_id")
p("N07", "nullfn", "select order_id, nvl(qty, '') from orders order by order_id", "select order_id, coalesce(qty, '') from orders order by order_id")
p("N08", "nullfn", "select order_id, nvl(qty::varchar, '') from orders order by order_id", "select order_id, coalesce(qty::varchar, '') from orders order by order_id")
p("N09", "nullfn", "select coalesce(null, null, 3)")
p("N10", "nullfn", "select nvl(cast(null as int), 5) + 1", "select coalesce(cast(null as int), 5) + 1")
p("N11", "nullfn", "select order_id, coalesce(nullif(trim(cust_code), ''), 'BLANK') from orders order by order_id")
p("N12", "nullfn", "select order_id, ifnull(nvl(promo_cd, pay_cd), 'X') from orders order by order_id",
  "select order_id, ifnull(coalesce(promo_cd, pay_cd), 'X') from orders order by order_id")
p("N13", "nullfn", "select count(nvl(qty, 0)), count(qty), count(*) from orders", "select count(coalesce(qty, 0)), count(qty), count(*) from orders")
p("N14", "nullfn", "select order_id, nvl2(ship_dt, 'SHIPPED', 'PENDING') from orders order by order_id",
  "select order_id, case when ship_dt is not null then 'SHIPPED' else 'PENDING' end from orders order by order_id")
p("N15", "nullfn", "select order_id, iff(qty > 5, 'BIG', 'SMALL') from orders order by order_id",
  "select order_id, case when qty > 5 then 'BIG' else 'SMALL' end from orders order by order_id")
p("N16", "nullfn", "select order_id, zeroifnull(qty) from orders order by order_id", "select order_id, coalesce(qty, 0) from orders order by order_id")
p("N17", "nullfn", "select order_id, nvl(amount, 0) * nvl(qty, 1) from orders order by order_id",
  "select order_id, coalesce(amount, 0) * coalesce(qty, 1) from orders order by order_id")
p("N18", "nullfn", "select sum(nvl(qty, 0)) / count(*) from orders", "select sum(coalesce(qty, 0)) / count(*) from orders")

# ---------------- C: CASE with aggregates ----------------
p("C01", "caseagg", "select store_id, sum(case when status = 'SHIPPED' then amount else 0 end) from orders group by store_id")
p("C02", "caseagg", "select channel_cd, count(case when qty > 5 then 1 end) from orders group by channel_cd")
p("C03", "caseagg", "select store_id, max(case when channel_cd = 'WEB' then order_dt end) from orders group by store_id")
p("C04", "caseagg", "select store_id, case when sum(amount) > 3000 then 'HIGH' else 'LOW' end as band from orders group by store_id")
p("C05", "caseagg", "select region_cd, case when count(*) > 15 then 'MANY' when count(*) > 10 then 'SOME' else 'FEW' end from orders group by region_cd having count(*) > 2")
p("C06", "caseagg", """select store_id, sum(case when status = 'SHIPPED' then case when qty > 5 then amount else amount / 2 end end)
  from orders group by store_id""")
p("C07", "caseagg", "select status, avg(case when channel_cd = 'WEB' then qty end) from orders group by status")
p("C08", "caseagg", "select store_id, case when min(order_dt) < '2023-03-01'::date then 'EARLY' else 'LATE' end from orders group by store_id")
p("C09", "caseagg", "select store_id, sum(nvl(case when promo_cd is not null then amount end, 0)) from orders group by store_id",
  "select store_id, sum(coalesce(case when promo_cd is not null then amount end, 0)) from orders group by store_id")
p("C10", "caseagg", "select count(distinct case when status = 'SHIPPED' then upper(trim(cust_code)) end) from orders")
p("C11", "caseagg", """select case when qty is null then 'none' when qty < 4 then 'low' else 'high' end as b, count(*), sum(amount)
  from orders group by case when qty is null then 'none' when qty < 4 then 'low' else 'high' end""")
p("C12", "caseagg", "select sum(case when status = 'CANCELLED' then 1 else 0 end) * 100.0 / count(*) from orders")

# ---------------- T: CAST ----------------
p("T01", "cast", "select order_id, cast(qty as varchar) from orders order by order_id")
p("T02", "cast", "select order_id, qty::varchar || '-' || store_id::varchar from orders order by order_id")
p("T03", "cast", "select cast('42' as int) + 1")
p("T04", "cast", "select '12.7'::int")
p("T05", "cast", "select order_id, cast(amount as decimal(18,2)) from orders order by order_id")
p("T06", "cast", "select order_id, round(amount::decimal(18,2), 2) from orders order by order_id")
p("T07", "cast", "select store_id, sum(amount)::decimal(18,2) from orders group by store_id")
p("T08", "cast", "select order_id, try_cast(num_txt as int) from orders order by order_id")
p("T09", "cast", "select order_id, try_cast(num_txt as double) from orders order by order_id")
p("T10", "cast", "select order_id, try_to_number(num_txt) from orders order by order_id",
  "select order_id, try_cast(num_txt as decimal(38,0)) from orders order by order_id")
p("T11", "cast", "select order_id, try_to_decimal(num_txt, 10, 2) from orders order by order_id",
  "select order_id, try_cast(num_txt as decimal(10,2)) from orders order by order_id")
p("T12", "cast", "select order_id, try_to_timestamp(ts_txt) from orders order by order_id",
  "select order_id, try_cast(ts_txt as timestamp) from orders order by order_id")
p("T13", "cast", "select order_id, cast(order_dt as varchar) from orders order by order_id")
p("T14", "cast", "select cast('2024-02-29' as date)")
p("T15", "cast", "select order_id, cast(amount as int) from orders order by order_id")
p("T16", "cast", "select order_id, cast(amount * 100 as bigint) from orders order by order_id")
p("T17", "cast", "select try_cast('abc' as date), try_cast('2024-13-01' as date), try_cast('2024-12-01' as date)")
p("T18", "cast", "select to_date('2024-03-15')", "select cast('2024-03-15' as date)")
p("T19", "cast", "select order_id, qty::decimal(10,2) from orders order by order_id")
p("T20", "cast", "select order_id, try_to_number(num_txt, 10, 2) from orders order by order_id",
  "select order_id, try_cast(num_txt as decimal(10,2)) from orders order by order_id")

# ---------------- S: set operations ----------------
p("S01", "setop", "select order_id, 'A' as src from orders where order_id <= 3 union all select order_id, 'B' from orders where order_id between 2 and 4 order by 1, 2")
p("S02", "setop", "select store_id from orders union select store_id from store")
p("S03", "setop", """(with a as (select order_id, amount from orders where store_id = 1) select order_id, amount from a)
  union all (with b as (select order_id, amount from orders where store_id = 2) select order_id, amount from b)""")
p("S04", "setop", "select 1 as k, null as v union all select 2, 3.5 union all select 3, null")
p("S05", "setop", """with u as (select store_id, amount from orders where channel_cd = 'WEB' union all
  select store_id, amount from orders where channel_cd = 'STORE') select store_id, count(*), sum(amount) from u group by store_id""")
p("S06", "setop", "select * from (select order_id from orders where qty > 9 union all select order_id from returns) x order by order_id limit 5")
p("S07", "setop", "select k, count(*) from (select status as k from orders union all select status from status_map) z group by k")
p("S08", "setop", "select store_id from store minus select store_id from orders where channel_cd = 'WEB'",
  "select store_id from store except select store_id from orders where channel_cd = 'WEB'")
p("S09", "setop", "select region_cd from region intersect select region_cd from orders")
p("S10", "setop", """select o.order_id, c.cust_name, null as prod_name from orders o join cust c on c.cust_code = o.cust_code
  union all select o.order_id, null, p.prod_name from orders o join prod p on p.prod_id = o.prod_id where o.order_id < 10""")
p("S11", "setop", """(with a as (select store_id, sum(amount) amt from orders group by store_id) select 'S' as t, store_id, amt from a)
  union all (with a as (select region_cd, count(*) n from orders group by region_cd) select 'R', null, n from a)""")

# ---------------- G: GROUP BY / DISTINCT ----------------
p("G01", "groupby", """select store_id, region_cd, channel_cd, status, promo_cd, cur_cd, pay_cd, rep_id,
  min(order_dt), max(order_dt), min(amount), max(qty), count(*)
  from orders group by store_id, region_cd, channel_cd, status, promo_cd, cur_cd, pay_cd, rep_id""")
p("G02", "groupby", "select distinct store_id, channel_cd from orders group by store_id, channel_cd")
p("G03", "groupby", "select distinct count(*) from orders group by store_id")
p("G04", "groupby", "select upper(trim(cust_code)), count(*) from orders group by upper(trim(cust_code))")
p("G05", "groupby", "select store_id, status, sum(qty) from orders group by 1, 2")
p("G06", "groupby", "select store_id, count(*) from orders group by store_id having count(*) > 10")
p("G07", "groupby", "select store_id, min(status), max(cust_code) from orders group by store_id")
p("G08", "groupby", "select count(distinct store_id), count(distinct channel_cd), count(distinct upper(trim(cust_code))) from orders")
p("G09", "groupby", "select nvl(promo_cd, 'NONE'), count(*) from orders group by nvl(promo_cd, 'NONE')",
  "select coalesce(promo_cd, 'NONE'), count(*) from orders group by coalesce(promo_cd, 'NONE')")
p("G10", "groupby", "select date_trunc('MONTH', order_dt) as m, count(*) from orders group by 1",
  "select cast(date_trunc('month', order_dt) as date) as m, count(*) from orders group by 1")
p("G11", "groupby", "select distinct upper(trim(cust_code)) as cc, max(amount) from orders group by upper(trim(cust_code))")
p("G12", "groupby", "select store_id, channel_cd, min(amount), max(amount), min(ship_dt), max(ship_dt) from orders group by store_id, channel_cd")

# ---------------- W: window / QUALIFY ----------------
p("W01", "window", """select order_id, cc from (select order_id, upper(trim(cust_code)) cc,
  row_number() over (partition by upper(trim(cust_code)) order by order_dt desc, order_id) rn from orders) x where rn = 1 order by cc""")
p("W02", "window", """select order_id, store_id from orders qualify row_number() over (partition by store_id order by amount desc, order_id) = 1 order by store_id""")
p("W03", "window", """select order_id, channel_cd from orders qualify rank() over (partition by channel_cd order by qty desc) = 1 order by order_id""")
p("W04", "window", "select order_id, sum(amount) over (partition by store_id) from orders order by order_id")
p("W05", "window", "select order_id, lag(order_id) over (order by order_dt, order_id), lead(qty, 2) over (order by order_dt, order_id) from orders order by order_id")
p("W06", "window", """with r as (select order_id, store_id, row_number() over (partition by store_id order by order_dt, order_id) rn from orders)
  select s.store_name, r.order_id from r join store s on s.store_id = r.store_id where r.rn = 1 order by s.store_id""")
p("W07", "window", "select order_id, dense_rank() over (partition by store_id order by qty) from orders order by order_id")
p("W08", "window", "select order_id, count(*) over () from orders where qty > 8 order by order_id")
p("W09", "window", """select order_id, sum(qty) over (partition by store_id order by order_dt, order_id rows between unbounded preceding and current row)
  from orders order by order_id""")
p("W10", "window", "select order_id, first_value(order_id) over (partition by channel_cd order by order_dt, order_id) from orders order by order_id")
p("W11", "window", """select upper(trim(cust_code)) cc, amount from orders where cust_code is not null
  qualify row_number() over (partition by upper(trim(cust_code)) order by amount desc nulls last, order_id) = 1 order by cc""")
p("W12", "window", """select o.order_id, c.cust_name from orders o join cust c on c.cust_code = upper(trim(o.cust_code))
  qualify row_number() over (partition by c.cust_code order by o.order_dt, o.order_id) <= 2 order by o.order_id""")

# ---------------- D: string-literal dates ----------------
p("D01", "strdate", "select count(*) from orders where order_dt between '1/1/1900' and '12/31/2099'",
  "select count(*) from orders where order_dt between date '1900-01-01' and date '2099-12-31'")
p("D02", "strdate", "select count(*) from orders where nvl(ship_dt, '12/31/2099') > '6/30/2024'",
  "select count(*) from orders where coalesce(ship_dt, date '2099-12-31') > date '2024-06-30'")
p("D03", "strdate", "select order_id, ifnull(ship_dt, '12/31/2099') from orders order by order_id",
  "select order_id, coalesce(ship_dt, date '2099-12-31') from orders order by order_id")
p("D04", "strdate", "select count(*) from orders where order_dt >= '1/1/2024'", "select count(*) from orders where order_dt >= date '2024-01-01'")
p("D05", "strdate", "select count(*) from orders where '1/1/1900' <= order_dt", "select count(*) from orders where date '1900-01-01' <= order_dt")
p("D06", "strdate", """select o.order_id, c.cust_name from orders o join cust c on c.cust_code = upper(trim(o.cust_code))
  and o.order_dt between c.eff_from and ifnull(c.eff_to, '12/31/2099') order by o.order_id""",
  """select o.order_id, c.cust_name from orders o join cust c on c.cust_code = upper(trim(o.cust_code))
  and o.order_dt between c.eff_from and coalesce(c.eff_to, date '2099-12-31') order by o.order_id""")
p("D07", "strdate", "select order_id, case when ship_dt is null then '1/1/1900' else ship_dt end from orders order by order_id",
  "select order_id, case when ship_dt is null then date '1900-01-01' else ship_dt end from orders order by order_id")
p("D08", "strdate", "select min(order_dt) from orders where order_dt > '06/01/2024'", "select min(order_dt) from orders where order_dt > date '2024-06-01'")
p("D09", "strdate", "select count(*) from orders where ship_dt between '01/01/2024' and '12/31/2024'",
  "select count(*) from orders where ship_dt between date '2024-01-01' and date '2024-12-31'")

# ---------------- L: LATERAL ----------------
LAT = "(select 'QTY' as k, o.qty as v union all select 'STORE', o.store_id union all select 'PROD', o.prod_id)"
p("L01", "lateral", f"select o.order_id, x.k, x.v from orders o join lateral {LAT} x on true where o.order_id <= 5 order by o.order_id, x.k")
p("L02", "lateral", f"select o.order_id, x.k, x.v from orders o, lateral {LAT} x where o.order_id <= 4 order by o.order_id, x.k")
p("L03", "lateral", """select o.order_id, x.k from orders o join lateral (select 'BIG' as k where o.qty > 8 union all
  select 'WEB' where o.channel_cd = 'WEB') x on true order by o.order_id, x.k""")
p("L04", "lateral", """select o.order_id, x.k from orders o left join lateral (select 'BIG' as k where o.qty > 8 union all
  select 'RET' from returns r where r.order_id = o.order_id) x on true where o.order_id <= 12 order by o.order_id, x.k""")
p("L05", "lateral", f"select x.k, count(*), sum(x.v) from orders o join lateral {LAT} x on true group by x.k")

# ---------------- K: generator / date functions ----------------
p("K01", "datefn", "select seq4() as n from table(generator(rowcount => 5)) order by n", "select range as n from range(5) order by n")
p("K02", "datefn", "select dateadd(day, seq4(), '2024-01-01'::date) as d from table(generator(rowcount => 7)) order by d",
  "select cast(date '2024-01-01' + cast(range as integer) as date) as d from range(7) order by d")
p("K03", "datefn", "select order_id, dayofweek(order_dt) from orders order by order_id")
p("K04", "datefn", """select dayofweek(d) as w, count(*) from (select dateadd(day, seq4(), '2024-01-01'::date) as d
  from table(generator(rowcount => 30))) g group by 1""",
  "select dayofweek(d) as w, count(*) from (select date '2024-01-01' + cast(range as integer) as d from range(30)) g group by 1")
p("K05", "datefn", "select order_id, dateadd(day, 30, order_dt) from orders order by order_id",
  "select order_id, order_dt + 30 from orders order by order_id")
p("K06", "datefn", "select dateadd(month, 1, '2024-01-31'::date)", "select cast(date '2024-01-31' + interval 1 month as date)")
p("K07", "datefn", "select date_trunc('DAY', '2024-03-15 13:45:10'::timestamp)",
  "select cast(date_trunc('day', timestamp '2024-03-15 13:45:10') as timestamp)")
p("K08", "datefn", "select order_id, date_trunc('MONTH', order_dt) from orders order by order_id",
  "select order_id, cast(date_trunc('month', order_dt) as date) from orders order by order_id")
p("K09", "datefn", "select date('2024-03-15 13:45:10'::timestamp)", "select cast(timestamp '2024-03-15 13:45:10' as date)")
p("K10", "datefn", "select current_date >= '2024-01-01'::date, datediff(day, current_date, current_date)",
  "select current_date >= date '2024-01-01', datediff('day', current_date, current_date)")
p("K11", "datefn", "select order_id, datediff(day, order_dt, ship_dt) from orders order by order_id",
  "select order_id, datediff('day', order_dt, ship_dt) from orders order by order_id")
p("K12", "datefn", "select order_id, year(order_dt), month(order_dt), day(order_dt) from orders order by order_id")
p("K13", "datefn", "select dateadd(day, -1, current_date) < current_date", "select current_date - 1 < current_date")
p("K14", "datefn", "select order_id, last_day(order_dt) from orders order by order_id")
p("K15", "datefn", "select count(*), sum(seq4()) from table(generator(rowcount => 1000))", "select count(*), sum(range) from range(1000)")
p("K16", "datefn", "select dateadd(day, 1, '2024-02-28'::date), dateadd(year, 1, '2024-02-29'::date)",
  "select date '2024-02-28' + 1, cast(date '2024-02-29' + interval 1 year as date)")
p("K17", "datefn", "select count(*) from orders where order_dt >= dateadd(day, -90, '2024-12-31'::date)",
  "select count(*) from orders where order_dt >= date '2024-12-31' - 90")

# ---------------- X: string functions ----------------
p("X01", "strfn", "select order_id, trim(descr), ltrim(descr), rtrim(descr) from orders order by order_id")
p("X02", "strfn", "select order_id, concat(status, '/', channel_cd) from orders order by order_id",
  "select order_id, status || '/' || channel_cd from orders order by order_id")
p("X03", "strfn", "select order_id, status || '-' || region_cd || '-' || store_id from orders order by order_id",
  "select order_id, status || '-' || region_cd || '-' || cast(store_id as varchar) from orders order by order_id")
p("X04", "strfn", "select order_id, lpad(cast(order_id as varchar), 6, '0') from orders order by order_id")
p("X05", "strfn", "select order_id, rpad(status, 10, '*') from orders order by order_id")
p("X06", "strfn", "select cust_code, substr(cust_name, 2, 3), substring(cust_name, 1, 4) from cust order by cust_code")
p("X07", "strfn", "select cust_code, left(cust_name, 3), right(cust_name, 2) from cust order by cust_code")
p("X08", "strfn", "select cust_code, upper(cust_name), lower(cust_name) from cust order by cust_code")
p("X09", "strfn", "select order_id, charindex('-', descr) from orders order by order_id",
  "select order_id, instr(descr, '-') from orders order by order_id")
p("X10", "strfn", "select order_id, position('e' in descr) from orders order by order_id")
p("X11", "strfn", "select charindex('-', 'a-b-c', 3), charindex('z', 'abc'), charindex('b', 'abcb', 1)",
  "select instr(substr('a-b-c', 3), '-') + 2, instr('abc', 'z'), instr('abcb', 'b')")
p("X12", "strfn", "select order_id from orders where cust_code like 'C0%' order by order_id")
p("X13", "strfn", "select order_id from orders where descr ilike '%BLUE%' order by order_id")
p("X14", "strfn", "select order_id, regexp_like(num_txt, '-?[0-9]+([.][0-9]+)?') from orders order by order_id",
  "select order_id, regexp_full_match(num_txt, '-?[0-9]+([.][0-9]+)?') from orders order by order_id")
p("X15", "strfn", "select regexp_like('C01', 'C0'), regexp_like('C01', 'C0.'), regexp_like('c01', 'C0.', 'i')",
  "select regexp_full_match('C01', 'C0'), regexp_full_match('C01', 'C0.'), regexp_full_match('c01', 'C0.', 'i')")
p("X16", "strfn", "select order_id, regexp_replace(descr, '[^0-9]', '') from orders order by order_id",
  "select order_id, regexp_replace(descr, '[^0-9]', '', 'g') from orders order by order_id")
p("X17", "strfn", "select order_id, replace(descr, '-', '_') from orders order by order_id")
p("X18", "strfn", "select order_id, to_char(order_dt, 'MM/DD/YYYY') from orders order by order_id",
  "select order_id, strftime(order_dt, '%m/%d/%Y') from orders order by order_id")
p("X19", "strfn", "select order_id, to_char(order_dt, 'YYYY-MM') from orders order by order_id",
  "select order_id, strftime(order_dt, '%Y-%m') from orders order by order_id")
p("X20", "strfn", "select order_id, length(descr), len(descr) from orders order by order_id",
  "select order_id, length(descr), length(descr) from orders order by order_id")
p("X21", "strfn", "select order_id, split_part(descr, '-', 2) from orders order by order_id")
p("X22", "strfn", "select order_id, startswith(descr, 'Item') from orders order by order_id",
  "select order_id, starts_with(descr, 'Item') from orders order by order_id")
p("X23", "strfn", "select lpad('abcdef', 3, '0'), rpad('ab', 5, 'xy'), lpad('', 2, '*')")
p("X24", "strfn", "select cust_code, upper(left(trim(cust_name), 1)) || lower(substr(trim(cust_name), 2)) from cust order by cust_code")
p("X25", "strfn", "select trim('**ab*', '*'), ltrim('0042', '0'), rtrim('xx  ')")
p("X26", "strfn", "select order_id, regexp_substr(descr, '[0-9]+') from orders order by order_id",
  "select order_id, nullif(regexp_extract(descr, '[0-9]+'), '') from orders order by order_id")
p("X27", "strfn", "select order_id, concat(cust_code, '|', status) from orders order by order_id",
  "select order_id, cust_code || '|' || status from orders order by order_id")
p("X28", "strfn", "select order_id from orders where regexp_like(trim(cust_code), '[Cc]0[1-4]') order by order_id",
  "select order_id from orders where regexp_full_match(trim(cust_code), '[Cc]0[1-4]') order by order_id")
p("X29", "strfn", "select order_id, upper(substr(trim(cust_code), 1, 1)) || right(trim(cust_code), 2) from orders order by order_id")
p("X30", "strfn", "select order_id, lpad(nvl(qty::varchar, ''), 3, '0') from orders order by order_id",
  "select order_id, lpad(coalesce(qty::varchar, ''), 3, '0') from orders order by order_id")

# ---------------- M: MERGE (scripts) ----------------
M = []
def m(i, setup, final, duck_setup=None, duck_final=None):
    M.append((i, "merge", [" ".join(s.split()) for s in setup], " ".join(final.split()),
              [" ".join(s.split()) for s in duck_setup] if duck_setup else None, " ".join(duck_final.split()) if duck_final else None))

CT = "create table tgt as select * from tgt0"
m("M01", [CT, """merge into tgt t using src0 s on t.k1 = s.k1 and t.k2 = s.k2
  when matched then update set val = s.val when not matched then insert (k1, k2, val, flag) values (s.k1, s.k2, s.val, 'NEW')"""],
  "select k1, k2, val, flag from tgt order by k1, k2")
m("M02", [CT, """merge into tgt t using src0 s on t.k1 = s.k1 and t.k2 = s.k2
  when matched and s.val > t.val then update set val = s.val, flag = 'UPD'"""], "select k1, k2, val, flag from tgt order by k1, k2")
m("M03", [CT, """merge into tgt t using src0 s on t.k1 = s.k1 and t.k2 = s.k2
  when matched and s.val > t.val then update set val = s.val, flag = 'UPD'
  when not matched then insert (k1, k2, val, flag) values (s.k1, s.k2, s.val, 'INS')"""], "select k1, k2, val, flag from tgt order by k1, k2")
m("M04", [CT, """merge into tgt t using src0 s on t.k1 = s.k1 and t.k2 = s.k2 when matched then delete"""],
  "select k1, k2, val, flag from tgt order by k1, k2")
m("M05", [CT, """merge into tgt t using (select k1, upper(k2) as k2, max(val) as val from src0 group by k1, upper(k2)) s
  on t.k1 = s.k1 and t.k2 = s.k2 when matched then update set val = s.val + 1
  when not matched then insert values (s.k1, s.k2, s.val, 'SUB')"""], "select k1, k2, val, flag from tgt order by k1, k2")
m("M06", [CT, """merge into tgt using src0 on tgt.k1 = src0.k1 and tgt.k2 = src0.k2
  when matched and src0.val < tgt.val then update set flag = 'LOW'
  when not matched then insert (k1, k2, val, flag) values (src0.k1, src0.k2, src0.val, null)"""],
  "select count(*), count(flag), sum(val) from tgt")
