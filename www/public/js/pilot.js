(async function () {
    const group = document.querySelector('.pilot-switch');
    const notes = {
        '': 'Each agent had six attempts. A missing call leaves the MCP comparison incomplete.',
        'mail-result': 'Mail · All eight solutions passed. Claude Code and Antigravity successfully called doctor.',
        'commit-uncertain': 'Commit · Seven solutions passed. Grok returned no code in the MCP arm. Two agents successfully called context.',
        'report-period': 'Report · Seven solutions passed. Grok needed permission to call context and returned no code.'
    };
    try {
        const response = await fetch(document.getElementById('pilot-data').href);
        if (!response.ok) return;
        const rows = (await response.json()).filter(row => row.phase === 'initial');
        if (rows.length !== 24) return;
        function select(button) {
            const task = button.dataset.task;
            for (const child of group.children) child.setAttribute('aria-pressed', String(child === button));
            for (const tr of document.querySelectorAll('.pilot tr[data-agent]')) {
                const trials = rows.filter(row => row.config.startsWith(tr.dataset.agent + '/') && (!task || task === row.task));
                const plain = trials.filter(row => row.config.endsWith('/plain'));
                const mcp = trials.filter(row => row.config.endsWith('/mcp'));
                const counts = [plain.filter(r => r.passed), mcp.filter(r => r.passed), mcp.filter(r => r.calls > 0)];
                counts.forEach((hits, i) => {
                    const cell = tr.cells[i + 1];
                    const total = i === 0 ? plain.length : mcp.length;
                    cell.textContent = hits.length + ' / ' + total;
                    cell.dataset.complete = String(hits.length === total);
                });
            }
            document.getElementById('pilot-detail').textContent = notes[task];
        }
        for (const button of group.children) button.addEventListener('click', () => select(button));
        select(group.firstElementChild);
        group.hidden = false;
    } catch {
        // Keep the server-rendered summary when the optional data file is unavailable.
    }
})();
