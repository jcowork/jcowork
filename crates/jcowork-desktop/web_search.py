#!/usr/bin/env python3
"""Usage: web_search.py QUERY [COUNT] [true|false]. stdout is a JSON array."""
import asyncio
import base64
from datetime import date, datetime, timedelta, timezone
import html
import http.client
import ipaddress
from itertools import zip_longest
import json
import math
import re
import socket
import sys
import unicodedata
from urllib.parse import parse_qs, quote, urljoin, urlsplit, urlunsplit

from bs4 import BeautifulSoup

BEIJING = timezone(timedelta(hours=8))
ENGINES = {
    'sogou': 'https://wap.sogou.com/web/searchList.jsp?keyword=',
    'bing': 'https://cn.bing.com/search?q=',
    '360': 'https://www.so.com/s?q=',
    '360-news': 'https://news.so.com/ns?q=',
}


TIMELY = re.compile(r'今天|今日|最新|近期|本周|新闻|实时|\b(?:latest|today|recent|news)\b', re.I)


async def download(url, *args):
    proc = await asyncio.create_subprocess_exec(
        'curl', '-q', '-gfsS', '--proto', '=http,https', '--max-time', '6',
        '--compressed', '--max-filesize', '3000000', *args, '--', url,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL)
    try:
        data, _ = await proc.communicate()
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()
    if proc.returncode or not data:
        raise OSError(f'curl exit {proc.returncode}')
    return data


def normalize_url(url):
    if not url or len(url) > 2048 or re.search(r'[\\\s\x00-\x1f]', url):
        return ''
    try:
        u = urlsplit(url)
        host = (u.hostname or '').lower().rstrip('.')
        if u.scheme not in ('http', 'https') or u.username is not None or u.port is not None:
            return ''
        if not re.fullmatch(r'[a-z0-9.-]+', host) or '.' not in host or host.endswith(('.local', '.localhost', '.internal')):
            return ''
        if re.fullmatch(r'[0-9.]+', host):
            return ''
    except ValueError:
        return ''
    params = [p for p in u.query.split('&') if not re.match(r'(?i)(utm_\w+|fbclid|gclid|msclkid)=', p)]
    return urlunsplit((u.scheme, host, u.path or '/', '&'.join(params), ''))


def destination(engine, href):
    try:
        u = urlsplit(href)
        args = parse_qs(u.query)
        if engine == 'sogou' and (not u.hostname or u.hostname.endswith('.sogou.com')):
            href = (args.get('url') or args.get('pcurl') or [''])[0]
        if engine == 'bing' and u.path == '/ck/a':
            key = args.get('u', [''])[0]
            href = base64.urlsafe_b64decode(key[2:] + '===').decode() if key.startswith('a1') else ''
        url = normalize_url(href)
        if re.search(r'(^|\.)(so|sogou|bing)\.com$', urlsplit(url).hostname or ''):
            return ''
        return url
    except (ValueError, UnicodeError):
        return ''


def parse_results(engine, data):
    soup = BeautifulSoup(data, 'html.parser')
    if engine == 'bing':
        cards = [(c, c.select_one('h2 a[href]')) for c in soup.select('li.b_algo')]
    elif engine == '360-news':
        cards = [(c, c.select_one('a[title][href]')) for c in soup.select('#news li.res-list')]
    elif engine == '360':
        cards = [(c, c.select_one('h3 a[data-mdurl]')) for c in soup.select('li.res-list')]
    else:
        cards = [(h.find_parent(class_='reactResult') or h.parent.parent, h.find_parent('a') or h.find('a'))
                 for h in soup.select('h2,h3')]
    results = []
    for card, link in cards:
        if not link or not card:
            continue
        url = destination(engine, link.get('data-mdurl') or link.get('href', ''))
        title = link.get('title') if engine == '360-news' else link.get_text()
        title = ' '.join(title.split())[:180]
        if not url or not title:
            continue
        if engine == '360-news':
            summary, stamp = card.select_one('.summary'), card.select_one('.time')
            snippet = ' '.join(summary.get_text().split())[:340] if summary else ''
            if stamp:
                snippet = stamp.get_text(strip=True) + ' ' + snippet
            results.append(dict(title=title, url=url, snippet=snippet, engine=engine))
            continue
        link.extract()
        body = card.select_one('.b_caption p, .res-desc, .res-comm-con') or card
        snippet = ' '.join(body.get_text(' ', strip=True).split())[:340]
        results.append(dict(title=title, url=url, snippet=snippet, engine=engine))
    return results[:20]


async def provider(engine, query):
    if engine == '360-news':
        query = re.sub(r'最新消息|今日新闻|最新新闻|最新动态|最新资讯|最新|今天|今日', '', query).strip() or query
    data = await download(ENGINES[engine] + quote(query, safe=''), '-L', '--proto-redir', '=https')
    return await asyncio.to_thread(parse_results, engine, data)


def lexical_terms(text):
    text = unicodedata.normalize('NFKC', text).casefold()
    terms = set()
    for word in re.findall(r'[\u3400-\u9fff]+|[a-z0-9]+', text):
        if word.isascii():
            if word not in {'a', 'an', 'the', 'of', 'in', 'on', 'to', 'for', 'is', 'what', 'how', 'latest', 'today'}:
                terms.add(word)
        elif len(word) == 1:
            terms.add(word)
        else:
            terms.update(word[i:i+2] for i in range(len(word)-1))
    return terms


def semantic_scores(texts):
    # Only the existing loopback Docling service sees the query and snippets.
    connection = http.client.HTTPConnection('127.0.0.1', 50060, timeout=2)
    try:
        connection.request('POST', '/embed', json.dumps({'texts': texts}), {'Content-Type': 'application/json'})
        response = connection.getresponse()
        if response.status != 200:
            return None
        vectors = json.loads(response.read(3000000))['embeddings']
        if len(vectors) != len(texts) or not vectors[0]:
            return None
        # Docling returns L2-normalized vectors.
        scores = [sum(a*b for a, b in zip(vectors[0], vec, strict=True)) for vec in vectors[1:]]
        return scores if all(math.isfinite(s) for s in scores) else None
    except (OSError, http.client.HTTPException, KeyError, TypeError, ValueError, IndexError):
        return None
    finally:
        connection.close()


def source_weight(host):
    if host.endswith(('.gov.cn', '.gov', '.edu.cn', '.edu', '.gov.uk', '.ac.cn')):
        return .10
    if host.startswith(('docs.', 'developer.')) or host in ('www.xinhuanet.com', 'www.news.cn', 'www.people.com.cn'):
        return .06
    return 0


def date_hint(text, today):
    match = re.search(r'(?<!\d)(20\d\d)[年./-](\d{1,2})[月./-](\d{1,2})(?!\d)', text)
    if match:
        try:
            return date(*map(int, match.groups()))
        except ValueError:
            return None
    match = re.match(r'\s*(\d+)\s*天前', text)
    if match and len(match[1]) <= 3 and int(match[1]) < 366:
        return today - timedelta(days=int(match[1]))
    if re.match(r'\s*(刚刚|今天|今日|\d{1,3}\s*(分钟|小时)前)', text):
        return today
    return None


def candidates(query, batches):
    by_url = {}
    site = re.search(r'\bsite:([\w.-]+)', query, re.I)
    for batch in batches:
        for pos, hit in enumerate(batch):
            url = normalize_url(hit.get('url'))
            if not url or not relevant(query, hit):
                continue
            host = urlsplit(url).hostname
            if site and not ('.' + host).endswith('.' + site[1].lower()):
                continue
            key = url.split('://', 1)[1].removeprefix('www.').rstrip('/')
            if key not in by_url:
                by_url[key] = dict(hit, url=url, host=host, rank=pos, engines=[])
            item = by_url[key]
            if hit['engine'] not in item['engines']:
                item['engines'].append(hit['engine'])
            item['rank'] = min(pos, item['rank'])
            if len(hit['snippet']) > len(item['snippet']):
                item['snippet'] = hit['snippet']
            if url.startswith('https:'):
                item['url'] = url
    return list(by_url.values())


def rank(query, items, scores, today):
    timely = TIMELY.search(query)
    keywords = re.sub(r'\bsite:\S+|你帮我看下|帮我查一下|最新消息|最新动态|今天|今日|最新|近期|本周|实时|请问', '', query, flags=re.I)
    terms = lexical_terms(keywords) or lexical_terms(query)
    years = set(re.findall(r'\b20\d\d\b|20\d\d(?=年)', query))
    ranked = []
    for i, hit in enumerate(items):
        title = lexical_terms(hit['title'])
        text = hit['title'] + ' ' + hit['snippet'] + ' ' + hit.get('content', '')
        common = terms & lexical_terms(text)
        similarity = max(0, scores[i]) if scores is not None else 0
        coverage = len(common) / max(1, len(terms))
        if (not common or coverage < .15 or (len(terms) >= 3 and common <= years)) and similarity < .56:
            continue
        score = .44*coverage + .19*len(title & terms)/max(1, len(terms)) + .32*similarity
        score += source_weight(hit['host']) + .04*(len(hit['engines'])-1) + .06/(1+hit['rank'])
        when = date_hint(hit.get('published', '') or hit['snippet'] or hit['title'], today)
        if not when:
            when = date_hint(urlsplit(hit['url']).path, today)
        if years and not any(y in text or y in hit.get('published', '') for y in years):
            score -= .12
        if timely and when:
            age = (today - when).days
            score += .22 if 0 <= age <= 2 else .08 if 3 <= age <= 14 else -.20 if age > 90 else 0
        ranked.append((score, hit))
    # Prefer different publishers, but fill remaining slots for niche queries.
    ordered, deferred, seen, hosts = [], [], set(), {}
    for _, hit in sorted(ranked, key=lambda pair: -pair[0]):
        key = re.sub(r'\W', '', hit['title'].casefold())
        if not key or key in seen:
            continue
        seen.add(key)
        host = hit['host'].removeprefix('www.')
        hosts[host] = hosts.get(host, 0) + 1
        (ordered if hosts[host] <= 2 else deferred).append(hit)
    return ordered + deferred


def extract_article(data, query):
    soup = BeautifulSoup(data, 'html.parser')
    meta = soup.select_one('meta[property="article:published_time"], meta[name="datePublished"], meta[name="pubdate"], meta[name="PubDate"], time[itemprop="datePublished"]')
    published = (meta.get('content') or meta.get('datetime') or '')[:10] if meta else ''
    for node in soup.select('nav,footer,aside,script,style,noscript,form,iframe,header,.ad,.sidebar,[hidden]'):
        node.decompose()
    root = soup.select_one('article,main,[role="main"],.article-content,.TRS_Editor,#content') or soup
    chunks = [' '.join(p.get_text(' ', strip=True).split())[:1000] for p in root.select('p,li,pre,tr,dd')[:400]]
    chunks = list(dict.fromkeys(c for c in chunks if len(c) >= 24))
    if not chunks:
        return {}
    terms = lexical_terms(query)
    best = sorted(range(len(chunks)), key=lambda i: -len(terms & lexical_terms(chunks[i])))[:3]
    result = {'content': '\n'.join(chunks[i] for i in best)[:1300]}
    if re.fullmatch(r'20\d\d-\d\d-\d\d', published):
        result['published'] = published
    return result


async def enrich(hit, query):
    # Pin the checked public address and validate every redirect separately.
    url = hit['url']
    for _ in range(3):
        parts = urlsplit(url)
        host = parts.hostname
        port = 443 if parts.scheme == 'https' else 80
        addresses = await asyncio.get_running_loop().getaddrinfo(host, port, type=socket.SOCK_STREAM)
        ips = [ipaddress.ip_address(addr[4][0]) for addr in addresses]
        if not ips or any(not ip.is_global or ip.is_multicast for ip in ips):
            return
        ip = next((str(ip) for ip in ips if ip.version == 4), f'[{ips[0]}]')
        raw = await download(url, '--noproxy', '*', '--resolve', f'{host}:{port}:{ip}',
                             '-w', '\n%{http_code}\n%{content_type}\n%{redirect_url}')
        data, code, mime, redirect = raw.rsplit(b'\n', 3)
        if code.startswith(b'3'):
            url = normalize_url(urljoin(url, redirect.decode()))
            if not url or not redirect:
                return
            continue
        if code == b'200' and b'html' in mime.lower():
            hit.update(await asyncio.to_thread(extract_article, data, query))
        return


BEIJING_SCHEDULE = "https://whlyj.beijing.gov.cn/ggfw/wh/202009/t20200904_1997492.html"
CITIES = {"北京": "beijing", "上海": "shanghai", "广州": "guangzhou", "深圳": "shenzhen",
          "杭州": "hangzhou", "成都": "chengdu", "南京": "nanjing", "武汉": "wuhan"}
CATEGORIES = {"讲座|沙龙|分享会": "salon", "展览|展会|看展": "exhibition",
              "音乐会|演唱会|音乐节": "music", "体育|赛事": "sports", "话剧|戏剧": "drama"}


def event_request(query, today):
    cities = [city for city in CITIES if city in query]
    if len(cities) != 1 or not re.search(r'活动|演出|展览|展会|看展|讲座|沙龙|分享会|音乐会|演唱会|音乐节|赛事|话剧|戏剧', query):
        return None
    if re.search(r'促销|优惠|打折|银行|股票|抽奖|政治|外交|交通管制|限行|招聘|停办|取消|活动中心|活动方案|活动策划|活动总结|site:', query):
        return None
    # A weekly/monthly request must not silently become a single-day search.
    match = re.search(r'(?:(\d{4})[年./-])?(\d{1,2})[月./-](\d{1,2})(?!\d)', query)
    if re.search(r'\d日?\s*(?:至|到|~|—)\s*\d', query):
        return None
    if match:
        year = re.search(r'(?<!\d)(20\d\d)(?!\d)', query)
        try:
            day = date(int(year[1]) if year else today.year, int(match[2]), int(match[3]))
        except ValueError:
            return None
    elif re.search('今天|今日|今晚|明天|明日|后天', query):
        day = today + timedelta(days=2 if '后天' in query else int(bool(re.search('明天|明日', query))))
    else:
        return None
    categories = [value for pattern, value in CATEGORIES.items() if re.search(pattern, query)]
    if '演出' in query or len(categories) > 1:
        categories.append('all')
    return cities[0], day, categories or ['all', 'exhibition', 'sports']


def clean_text(value):
    return ' '.join(html.unescape(re.sub('<[^>]+>', '', value)).split())


def performances(source, day, categories):
    seen = set()
    for row in re.findall(r'<tr\b[^>]*>(.*?)</tr>', source, re.S | re.I):
        cols = [clean_text(c) for c in re.findall(r'<td\b[^>]*>(.*?)</td>', row, re.S | re.I)]
        if len(cols) < 5:
            continue
        when, venue, genre, title = cols[1:5]
        try:
            start = datetime.strptime(when, '%Y/%m/%d %H:%M')
        except ValueError:
            continue
        if start.date() != day or not title or not venue or title in seen:
            continue
        if 'all' not in categories and not any(re.search(k, genre + title) for k, v in CATEGORIES.items() if v in categories):
            continue
        seen.add(title)
        yield {'title': title, 'url': BEIJING_SCHEDULE,
               'snippet': f'北京市文化和旅游局商业演出排期 | {when} | {venue} | {genre}'}


def local_events(source, city, day):
    for card in source.split('class="list-entry"')[1:]:
        link = re.search(r'href="(https://www.douban.com/event/\d+/)"', card)
        name = re.search(r'itemprop="summary">([^<]+)', card)
        place = re.search(r'itemprop="location" content="([^"]+)"', card)
        times = re.findall(r'itemprop="(?:start|end)Date" datetime="([^"]+)"', card)
        if not (link and name and place and city in place[1] and len(times) == 2):
            continue
        try:
            start, end = (datetime.fromisoformat(t) for t in times)
        except ValueError:
            continue
        if not start.date() <= day <= end.date():
            continue
        timing = f'{start:%Y-%m-%d %H:%M} 至 {end:%Y-%m-%d %H:%M}'
        if start.date() != end.date():
            timing += '（活动周期，当日开放时间需另核实）'
        yield {'title': clean_text(name[1]), 'url': link[1],
               'snippet': f'豆瓣同城 | {timing} | {clean_text(place[1])}'}


async def calendar_page(url):
    # Only fixed public calendar URLs are passed here. No user-supplied URLs.
    try:
        data = await download(url, '-L', '--proto-redir', '=https')
        return data.decode('utf-8', 'replace')
    except OSError:
        return ''


async def search_events(query):
    now = datetime.now(timezone(timedelta(hours=8)))
    today = now.date()
    request = event_request(query, today)
    if not request:
        return []
    city, day, categories = request
    period = {0: 'today', 1: 'tomorrow'}.get((day - today).days, 'week')
    urls = [f'https://www.douban.com/location/{CITIES[city]}/events/{period}-{category}'
            for category in categories[:3]]
    if city == '北京' and set(categories) & {'all', 'music', 'drama'}:
        urls.insert(0, BEIJING_SCHEDULE)
    pages = await asyncio.gather(*(calendar_page(url) for url in urls))
    groups = []
    for url, page in zip(urls, pages):
        if url == BEIJING_SCHEDULE:
            shows = list(performances(page, day, categories))
            # Prefer major venues in the limited result window.
            shows.sort(key=lambda r: not any(k in r['snippet'] for k in ('大剧院', '保利剧院', '音乐厅')))
            groups.append(shows)
        else:
            groups.append(list(local_events(page, city, day)))
    merged = {}
    for row in zip_longest(*groups):
        for item in row:
            if item:
                merged.setdefault(item['title'], item)

    def priority(item):
        text = item['snippet']
        if '活动周期' in text:
            return 2
        if day == today:
            times = re.findall(r' (\d{2}:\d{2})', text)
            if times and times[-1] < now.strftime('%H:%M'):
                return 1
        return 0

    items = [item for item in merged.values() if matches_topic(query, item['title'] + ' ' + item['snippet'])]
    return sorted(items, key=priority)


def matches_topic(query, text):
    if re.search(r'科技|人工智能|大模型|开发者|(?<![a-z])AI(?![a-z])', query, re.I):
        return bool(re.search('科技|人工智能|技术|编程|机器人|大模型|开发者|AI', text, re.I))
    return True


def relevant(query, result):
    url = result.get('url', '')
    if not url.startswith(('https://', 'http://')):
        return False
    if re.search('备案|ICP', query, re.I):
        return True
    if 'beian.miit.gov.cn' in url:
        return False
    text = result.get('title', '') + ' ' + result.get('snippet', '')
    if re.search(r'ICP[备证]|公安备案|京公网安备', result.get('title', ''), re.I):
        return False
    cities = [city for city in CITIES if city in query]
    if cities and re.search('活动|演出|展览|讲座|沙龙|赛事|音乐会|演唱会', query):
        if not matches_topic(query, text):
            return False
        if not any(city in text for city in cities):
            return False
        if not re.search('活动|演出|展览|展会|讲座|沙龙|音乐|演唱|剧院|开幕|论坛|发布会|赛事|大会|峰会|分享会|市集|节庆', text):
            return False
    return True


async def search(query: str, num_results: int = 20, fetch_contents: bool = True) -> list[dict]:
    query = query.strip()
    if not query:
        raise ValueError('Empty search query')
    limit = max(1, min(20, num_results))
    events = await search_events(query)
    if events:
        return events[:limit]
    engines = [key for key in ENGINES if key != '360-news' or TIMELY.search(query)]
    replies = await asyncio.gather(*(asyncio.wait_for(provider(name, query), 8)
                                     for name in engines), return_exceptions=True)
    batches = [r for r in replies if isinstance(r, list)]
    if not any(batches) and len(batches) != len(engines):
        errors = ', '.join(f'{name}: {type(err).__name__}' for name, err in zip(engines, replies) if isinstance(err, Exception))
        raise RuntimeError('Search providers unavailable: ' + errors)
    items = candidates(query, batches)
    if not items:
        return []
    today = datetime.now(BEIJING).date()
    texts = [query[:320]] + [(h['title'] + ' ' + h['snippet'])[:320] for h in items]
    scores = await asyncio.to_thread(semantic_scores, texts)
    ordered = rank(query, items, scores, today)
    if fetch_contents and ordered:
        await asyncio.gather(*(asyncio.wait_for(enrich(h, query), 5) for h in ordered[:min(limit, 3)]),
                             return_exceptions=True)
        ordered = rank(query, items, scores, today)
    return ordered[:limit]


def main():
    if len(sys.argv) < 2:
        print(json.dumps({"error": "Usage: web_search.py <query> [num_results] [fetch_contents]"}))
        sys.exit(1)

    query = sys.argv[1]
    num_results = int(sys.argv[2]) if len(sys.argv) > 2 else 20
    fetch_contents = sys.argv[3].lower() == "true" if len(sys.argv) > 3 else True

    try:
        results = asyncio.run(search(query, num_results, fetch_contents))
        print(json.dumps(results, ensure_ascii=False))
    except Exception as e:
        print(json.dumps({"error": str(e)}))
        sys.exit(1)


if __name__ == "__main__":
    main()
