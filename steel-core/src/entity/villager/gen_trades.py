#!/usr/bin/env python3
"""Eternal: flattens vanilla 26.4 villager trade sets into villager/trades.json.
Usage: gen_trades.py <extracted data/minecraft dir> <out.json>. Trades needing item modifiers
(enchants, maps, dyes, potions, stew) are skipped."""
import json, sys, os
root, out = sys.argv[1], sys.argv[2]
def load(p): return json.load(open(os.path.join(root, p + '.json')))
def resolve(entry, seen=None):
    if entry.startswith('#'):
        t = load('tags/villager_trade/' + entry[1:].split(':', 1)[1])
        r = []
        for v in t['values']:
            r += resolve(v)
        return r
    return [entry.split(':', 1)[1]]
def variants(d):
    p = d.get('merchant_predicate')
    if not p: return None
    v = p['predicate']['minecraft:predicates']['minecraft:villager/variant']
    if isinstance(v, str): v = [v]
    return [x.split(':', 1)[1] for x in v]
res = []
for prof in sorted(os.listdir(os.path.join(root, 'trade_set'))):
    if prof == 'wandering_trader': continue
    for lvl in range(1, 6):
        fp = 'trade_set/%s/level_%d' % (prof, lvl)
        if not os.path.exists(os.path.join(root, fp + '.json')): continue
        ts = load(fp)
        trades = []
        for tid in dict.fromkeys(resolve(ts['trades'])):
            d = load('villager_trade/' + tid)
            if 'given_item_modifier' in d or 'components' in d['wants'] or 'double_trade_price_enchantments' in d: continue
            if not isinstance(d['wants'].get('count', 1), int) or not isinstance(d['gives'].get('count', 1), int): continue
            t = {'w': [d['wants']['id'], d['wants'].get('count', 1)],
                 'g': [d['gives']['id'], d['gives'].get('count', 1)],
                 'mu': d.get('max_uses', 4), 'xp': d.get('xp', 1), 'd': d.get('reputation_discount', 0)}
            if 'additional_wants' in d:
                t['w2'] = [d['additional_wants']['id'], d['additional_wants'].get('count', 1)]
            v = variants(d)
            if v: t['v'] = v
            trades.append(t)
        res.append({'p': prof, 'l': lvl, 'n': ts.get('amount', 1), 't': trades})
json.dump(res, open(out, 'w'), separators=(',', ':'))
print(len(res), sum(len(r['t']) for r in res))
