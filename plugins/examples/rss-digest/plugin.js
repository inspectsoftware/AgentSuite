// rss-digest: the newest items of an RSS or Atom feed as a short digest, optionally saved to
// the brain. Fetches only the hosts its manifest's http_allow lists (the human approved them);
// `xml` digests a feed you already have, with no fetch at all.
import { fetch } from 'agentsuite:plugin/http-fetch@0.1.0';
import { remember } from 'agentsuite:plugin/brain-remember@0.1.0';

const ENTITIES = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };

function text(s) {
  return s
    .replace(/<!\[CDATA\[([\s\S]*?)\]\]>/g, '$1')
    .replace(/<[^>]+>/g, '')
    .replace(/&(#x?[0-9a-f]+|\w+);/gi, (m, e) => {
      if (e[0] === '#') {
        const hex = e[1] === 'x' || e[1] === 'X';
        return String.fromCodePoint(parseInt(e.slice(hex ? 2 : 1), hex ? 16 : 10));
      }
      return ENTITIES[e] ?? m;
    })
    .replace(/\s+/g, ' ')
    .trim();
}

function field(block, tag) {
  const m = block.match(new RegExp(`<${tag}(?:\\s[^>]*)?>([\\s\\S]*?)</${tag}>`, 'i'));
  return m ? text(m[1]) : '';
}

function parse(xml, limit) {
  const items = [];
  const re = /<(item|entry)[\s>]([\s\S]*?)<\/\1>/gi;
  let m;
  while ((m = re.exec(xml)) && items.length < limit) {
    const block = m[2];
    const atomLink = block.match(/<link[^>]*href="([^"]+)"/i);
    items.push({
      title: field(block, 'title').slice(0, 160),
      link: field(block, 'link') || (atomLink ? atomLink[1] : ''),
      date: field(block, 'pubDate') || field(block, 'updated') || field(block, 'published'),
    });
  }
  const channel = xml.replace(/<(item|entry)[\s>][\s\S]*$/i, '');
  return { feed: field(channel, 'title').slice(0, 160), items };
}

export function describe() {
  return {
    name: 'rss-digest',
    description:
      'Digests an RSS or Atom feed: its newest items (title, link, date). url is fetched over HTTPS (hosts the human approved), or pass the feed as xml. ' +
      'remember:true saves the digest as a memory. Example: plugin_rss_digest({"url":"https://hnrss.org/frontpage","limit":5})',
    inputSchema: JSON.stringify({
      type: 'object',
      properties: {
        url: { type: 'string', description: 'Feed URL (https)' },
        xml: { type: 'string', description: 'The feed itself, instead of url' },
        limit: { type: 'integer', minimum: 1, maximum: 50, description: 'Items to keep (default 10)' },
        remember: { type: 'boolean', description: 'Save the digest as a memory (untrusted)' },
      },
      additionalProperties: false,
    }),
    capabilities: ['brain-remember', 'http-fetch'],
  };
}

export function call(input) {
  const args = JSON.parse(input);
  const limit = args.limit ?? 10;
  let xml = args.xml;
  if (xml === undefined) {
    if (!args.url) throw 'give url (an https feed) or xml (the feed itself)';
    const res = fetch(args.url);
    if (res.status !== 200) throw `${args.url} answered HTTP ${res.status}`;
    xml = new TextDecoder().decode(res.body);
  }
  const digest = parse(xml, limit);
  if (digest.items.length === 0) throw 'no <item> or <entry> found: is it an RSS or Atom feed?';
  const out = { feed: digest.feed, count: digest.items.length, items: digest.items };
  if (args.remember) {
    const body = digest.items.map((i) => `- ${i.title} ${i.link}`).join('\n');
    out.memory = remember(`Digest of ${digest.feed || args.url || 'a feed'}`, body, ['rss']);
  }
  return JSON.stringify(out);
}
