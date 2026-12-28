import asyncio
import unittest
from datetime import date
from unittest.mock import AsyncMock, patch
from pathlib import Path
import web_search as web


class EventSearch(unittest.IsolatedAsyncioTestCase):
    def test_request(self):
        today = date(2026, 12, 28)
        for q in ('你帮我看下今天北京有什么重要活动', '北京 12月28日 展览 演出 活动 2026',
                  '北京 2026年12月28日 重要活动'):
            self.assertEqual(web.event_request(q, today)[:2], ('北京', today))
        self.assertEqual(web.event_request('北京明天讲座', today)[1], date(2026, 12, 29))
        for q in ('北京本周活动', '北京今天银行优惠活动', '北京2月30日演出', '今天深圳北京活动'):
            self.assertIsNone(web.event_request(q, today))

    def test_calendar(self):
        row = '<tr><td>1</td><td>2026/12/28 14:00</td><td>北京剧场</td><td>话剧</td><td>节目</td></tr>'
        rows = row * 2 + row.replace('12/28', '12/29').replace('节目', '次日')
        self.assertEqual(len(list(web.performances(rows, date(2026,12,28), ['all']))), 1)
        self.assertFalse(list(web.performances(rows, date(2026,12,28), ['music'])))

    def test_listing(self):
        page = """<li class="list-entry"><a href="https://www.douban.com/event/12/">
        <span itemprop="summary">分享会</span>
        <time itemprop="startDate" datetime="2026-12-27T10:00:00"></time>
        <time itemprop="endDate" datetime="2026-12-29T18:00:00"></time>
        <meta itemprop="location" content="北京 海淀区"></li>"""
        self.assertIn('需另核实', next(web.local_events(page, '北京', date(2026,12,28)))['snippet'])
        self.assertFalse(list(web.local_events(page, '北京', date(2026,12,30))))
        self.assertFalse(list(web.local_events(page, '上海', date(2026,12,28))))
        self.assertFalse(web.matches_topic('北京 讲座 沙龙 科技分享会', '西服马甲立裁制版线下讲座'))

    def test_desktop_copy(self):
        root = Path(__file__).resolve().parents[1]
        self.assertEqual(Path(web.__file__).read_bytes(), (root / 'crates/jcowork-desktop/web_search.py').read_bytes())


def hit(title, url='https://example.org/page', snippet='', engine='bing'):
    return dict(title=title, url=url, snippet=snippet, engine=engine)


class GeneralSearch(unittest.IsolatedAsyncioTestCase):
    async def test_parallel_filter_and_degrade(self):
        started = set()
        ready = asyncio.Event()

        async def simulate(name, query):
            started.add(name)
            if len(started) == 3:
                ready.set()
            await asyncio.wait_for(ready.wait(), .5)
            if name == '360':
                raise TimeoutError()
            if name == 'bing':
                return [hit('北京展览活动')]
            return [hit('京ICP证050897号'), hit('短剧'), hit('Online Virtual Keyboard')]
        with patch.object(web, 'provider', simulate), patch.object(web, 'semantic_scores', return_value=None):
            hits = await web.search('北京展览', fetch_contents=False)
            self.assertEqual([h['title'] for h in hits], ['北京展览活动'])
            self.assertEqual(started, {'bing', '360', 'sogou'})

    async def test_no_providers(self):
        with patch.object(web, 'provider', AsyncMock(side_effect=TimeoutError)):
            with self.assertRaisesRegex(RuntimeError, 'unavailable'):
                await web.search('新闻')

    def test_parsers(self):
        fixtures = {
            'bing': '<li class="b_algo"><h2><a href="https://a.org/">标题</a></h2><p>摘要</p></li>',
            'sogou': '<div class="reactResult"><a href="./id=1?url=https%3A%2F%2Fa.org"><h3>标题</h3></a>摘要</div>',
            '360': '<li class="res-list"><h3><a data-mdurl="https://a.org">标题</a></h3>摘要</li>',
            '360-news': '<ul id="news"><li class="res-list"><a href="https://a.org" title="标题"><p class="summary">摘要</p></a></li></ul>',
        }
        for engine, body in fixtures.items():
            self.assertEqual(web.parse_results(engine, body), [hit('标题', 'https://a.org/', '摘要', engine)])

    def test_canonical_and_site(self):
        rows = [[hit('网页', 'https://a.org/post?utm_source=a&id=2#x')],
                [hit('网页', 'https://a.org/post?id=2', engine='360'), hit('伪站', 'https://nota.org')]]
        items = web.candidates('网页 site:a.org', rows)
        self.assertEqual(len(items), 1)
        self.assertEqual(items[0]['engines'], ['bing', '360'])
        self.assertEqual(items[0]['url'], 'https://a.org/post?id=2')

    def test_rank_semantic_and_fallback(self):
        items = web.candidates('人工智能', [[hit('AI', 'https://a.org'), hit('键盘', 'https://b.org')]])
        self.assertEqual(web.rank('人工智能', items, [.88,.15], date.today()), items[:1])
        self.assertEqual(web.rank('人工智能', items, None, date.today()), [])

    def test_recency_and_source(self):
        rows = [hit('空间站旧闻', 'https://a.org','2023年1月1日'),
                hit('空间站动态', 'https://b.org','2026年12月28日'),
                hit('空间站报道', 'https://a.gov.cn','2026年12月28日')]
        ranked = web.rank('空间站 最新消息', web.candidates('空间站', [rows]), None, date(2026,12,28))
        self.assertEqual([h['host'] for h in ranked], ['a.gov.cn','b.org','a.org'])

    def test_diversity_and_title_deduplication(self):
        rows = [hit('快讯' + str(i), 'https://a.org/' + str(i)) for i in range(3)]
        rows.extend([hit('快讯0', 'https://b.org/0'), hit('快讯汇总', 'https://b.org/1')])
        ranked = web.rank('快讯', web.candidates('快讯', [rows]), None, date.today())
        self.assertEqual(len(ranked), 4)
        self.assertEqual([r['host'] for r in ranked[:3]], ['a.org', 'a.org', 'b.org'])

    async def test_excerpt_failure_keeps_links(self):
        with patch.object(web, 'provider', AsyncMock(return_value=[hit('文档')])) as provider, \
             patch.object(web, 'semantic_scores', return_value=None), \
             patch.object(web, 'enrich', AsyncMock(side_effect=TimeoutError)):
            results = await web.search('最新文档')
            self.assertEqual(results[0]['url'], 'https://example.org/page')
            self.assertEqual(provider.await_count, 4)
            self.assertNotIn('content', results[0])

    def test_extract(self):
        page = '<meta name="pubdate" content="2026-01-02"><nav>navigation</nav><article><p>' + '无关内容'*20 + '</p><p>' + '这里讨论空间站。'*10 + '</p></article>'
        result = web.extract_article(page, '空间站')
        self.assertTrue(result['content'].startswith('这里讨论空间站'))
        self.assertNotIn('navigation', result['content'])
        self.assertEqual(result['published'], '2026-01-02')

    async def test_redirect_rechecks_destination(self):
        loop = asyncio.get_running_loop()
        answers = [[(2,1,6,'',(ip,443))] for ip in ('8.8.8.8','127.0.0.1')]
        with patch.object(loop, 'getaddrinfo', AsyncMock(side_effect=answers)), \
             patch.object(web, 'download', AsyncMock(return_value=b'\n302\ntext/html\nhttps://a.org/other')) as fetch:
            await web.enrich(hit('test'), 'query')
            self.assertEqual(fetch.await_count, 1)
            self.assertIn('example.org:443:8.8.8.8', fetch.await_args.args)

    def test_disallowed_urls(self):
        for url in ['file:///tmp/test','http://localhost/', 'http://127.0.0.1/', 'https://bad.org@a.org/', 'http://a.org:8000/']:
            self.assertFalse(web.normalize_url(url))


if __name__ == '__main__':
    unittest.main()
