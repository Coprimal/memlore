-- Cumulative installer downloads per release and platform (.dmg, .AppImage,
-- .deb, -setup.exe), as GitHub last reported them.
-- Source: the newest snapshot row per (tag, asset). Covers every source,
-- including the Releases page. Blind spot: no country, and no history before
-- the first cron run.
SELECT s.tag,
       CASE
         WHEN s.asset LIKE '%.dmg' THEN 'mac'
         WHEN s.asset LIKE '%.AppImage' THEN 'linux-appimage'
         WHEN s.asset LIKE '%.deb' THEN 'linux-deb'
         ELSE 'windows'
       END AS platform,
       s.asset, s.count AS total, s.day AS as_of
FROM snapshots s
WHERE (s.asset LIKE '%.dmg' OR s.asset LIKE '%.AppImage' OR s.asset LIKE '%.deb'
       OR s.asset LIKE '%-setup.exe')
  AND s.day = (SELECT MAX(day) FROM snapshots n WHERE n.tag = s.tag AND n.asset = s.asset)
ORDER BY s.tag DESC, platform, s.asset;
