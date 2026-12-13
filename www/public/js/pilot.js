(async function () {
    const agents = {claude: 'Claude Code', codex: 'Codex', agy: 'Gemini Neon', grok: 'Grok Build'};
    const tasks = {
        'commit-uncertain': {
            question: document.querySelector('#question').textContent,
            summary: 'Two different orders, exactly two notifications. Replaying the first order must not send a third. The refused order must stay rejected.',
            extra: 'If lookup finds no receipt, propagate the original error after one submit and one lookup.',
            result: '2 orders · 2 notifications · refusal preserved'
        },
        'mail-result': {
            question: 'Count accepted and refused messages. A failed delivery must not increase the success count or interrupt the rest of the batch.',
            summary: 'One success and one failure in either order. The empty batch must return two zeroes.',
            extra: 'Three failures and one success. Visit each item exactly once, in order.',
            result: 'Both orders returned [1, 1] · empty batch [0, 0]'
        },
        'report-period': {
            question: 'Export every January date for a single tenant from a multi-year contract. Filtering only the latest 1,000 entries loses the entire month.',
            summary: 'All 31 January dates in order at page sizes 1, 7 and 100. No other tenant’s rows. An empty period must return no dates.',
            extra: 'Sort unsorted rows, include both boundary dates and reject a zero page size.',
            result: '31 dates at each page size · empty period []'
        }
    };
    const group = document.querySelector('.pilot-switch');
    const cards = document.querySelector('.pilot-cards');
    const fallback = document.querySelector('#fallback');
    const node = (tag, text, cls) => {
        const el = document.createElement(tag);
        if (text != null) el.textContent = text;
        if (cls) el.className = cls;
        return el;
    };
    function source(text) {
        const pre = node('pre', null, 'solution');
        const code = node('code');
        for (const token of text.split(/("[^"\n]*"|\b(?:try|catch|def|end|if|else|throw|while|return|for|in|unless)\b)/g)) {
            if (token.startsWith('"')) code.append(node('span', token, 'literal'));
            else if (/^[a-z]+$/.test(token)) code.append(node('span', token));
            else code.append(token);
        }
        pre.append(code);
        return pre;
    }
    function disclosure(label, value) {
        const details = node('details');
        details.append(node('summary', label), node('pre', JSON.stringify(value, null, 2)));
        return details;
    }
    function output(row) {
        const box = node('div', null, 'submission');
        const label = !row.code ? 'No submission' : row.passed ? 'Passed' : 'Failed';
        const meta = node('div', null, 'submission-meta');
        meta.append(node('strong', label, row.passed ? 'ok' : 'problem'),
                    node('span', row.seconds + ' s'),
                    node('span', row.tokens == null ? 'Tokens unavailable' : row.tokens.toLocaleString('en-US') + ' tokens'));
        box.append(meta);
        if (row.code) box.append(source(row.code));
        else box.append(node('p', row.reason === 'timeout' ? 'The CLI timed out.' :
            'No single Soli code block was available to run. The grader cannot assess the implementation.', 'absent'));
        const results = node('div', null, 'evidence');
        if (row.code) {
            results.append(node('p', row.passed ? tasks[row.task].result : 'The primary check did not pass.'));
            results.append(node('p', row.extra.passed ? 'Edge case passed' : 'Edge case failed',
                                row.extra.passed ? 'ok' : 'problem'));
            results.append(disclosure('Expected vs. actual', {
                exercise: {expected: row.expected, actual: row.actual ?? null},
                edgeCase: row.extra
            }));
        }
        if (row.calls) {
            for (const call of row.trace) {
                const data = JSON.parse(call.result);
                const fact = data.facts?.[0];
                const finding = data.findings?.[0];
                const detail = fact ? 'Found a call in ' + fact.owner + ' at ' + fact.file + ':' + fact.line
                    : finding ? finding.code + ' · ' + finding.remedy : 'Response received';
                results.append(node('p', call.tool + ' · ' + detail, 'trace-note'),
                    disclosure('MCP request and response', {tool: call.tool, arguments: call.arguments, result: data}));
            }
        } else {
            const note = row.config.endsWith('/plain') ? 'No tool requested.' :
                row.permission_required ? 'Permission required. No successful call.' :
                row.listed ? 'Tools listed. No successful call recorded.' : 'No successful call recorded.';
            results.append(node('p', note, 'trace-note'));
        }
        box.append(results);
        return box;
    }
    try {
        const response = await fetch(document.querySelector('#pilot-data').href);
        if (!response.ok) return;
        const rows = await response.json();
        if (rows.length !== 24) return;
        let task = 'commit-uncertain';
        const sides = [];
        function draw() {
            const selected = sides.map(({agent, arm, content}) => {
                const row = rows.find(r => r.task === task && r.config.startsWith(agent.value + '/') &&
                    r.config.endsWith('/' + arm.value));
                content.replaceChildren(output(row));
                return row;
            });
            const [a, b] = selected;
            const sameCode = a.code && b.code && a.code === b.code;
            const note = a === b ? 'You selected the same trial twice. Change either menu to compare.' :
                !a.code || !b.code ? 'A missing submission prevents a code comparison.' :
                sameCode ? 'The submitted functions are identical.' :
                a.code.replace(/\n\s*\n/g, '\n') === b.code.replace(/\n\s*\n/g, '\n') ?
                    'Only blank lines differ.' : 'The implementations differ.';
            const outcome = a.code && b.code && a.actual !== undefined &&
                JSON.stringify(a.actual) === JSON.stringify(b.actual) ? ' Both returned the same exercise output.' : '';
            let delta = '';
            if (a !== b && a.code && b.code && sides[0].agent.value === sides[1].agent.value) {
                const [plain, mcp] = a.config.endsWith('/plain') ? [a, b] : [b, a];
                const elapsed = mcp.seconds - plain.seconds;
                const change = mcp.tokens - plain.tokens;
                const usage = plain.tokens != null && mcp.tokens != null ?
                    ' and used ' + Math.abs(change).toLocaleString('en-US') + (change < 0 ? ' fewer' : ' more') + ' tokens' : '';
                delta = ' The MCP trial took ' + Math.abs(elapsed).toFixed(2) + ' s ' +
                    (elapsed < 0 ? 'less' : 'longer') + usage + '.';
            }
            document.querySelector('#difference').textContent = note + outcome + delta;
        }
        function menu(entries, initial, title) {
            const select = node('select');
            select.setAttribute('aria-label', title);
            for (const [value, label] of Object.entries(entries)) select.add(new Option(label, value));
            select.value = initial;
            select.addEventListener('change', draw);
            return select;
        }
        for (const side of ['Left', 'Right']) {
            const card = node('div', null, 'solution-card');
            const controls = node('div', null, 'solution-controls');
            const agent = menu(agents, side === 'Left' ? 'claude' : 'codex', side + ' agent');
            const arm = menu({plain: 'Unaided', mcp: 'MCP requested'}, 'mcp', side + ' mode');
            const content = node('div');
            controls.append(agent, arm);
            card.append(controls, content);
            cards.append(card);
            sides.push({agent, arm, content});
        }
        function choose(button) {
            task = button.dataset.task;
            for (const child of group.children) child.setAttribute('aria-pressed', String(child === button));
            document.querySelector('#question').textContent = tasks[task].question;
            const trials = rows.filter(r => r.task === task);
            const summary = document.querySelector('#outcome');
            summary.replaceChildren(node('strong', trials.filter(r => r.passed).length + ' of 8 passed'),
                node('span', tasks[task].summary), node('span', 'Extra check · ' + tasks[task].extra));
            draw();
        }
        for (const button of group.children) button.addEventListener('click', () => choose(button));
        choose(group.firstElementChild);
        group.hidden = false;
        document.querySelector('#explorer').hidden = false;
        fallback.hidden = true;
    } catch {
        fallback.textContent = 'The comparison could not load. Download the recorded solutions below.';
    }
})();
