import { describe, expect, it } from 'vitest';
import { createRequestGate } from './requestGate';

describe('request gate', () => {
	it('ignores a late View answer after the session was locked or expired', () => {
		const gate = createRequestGate();
		const view = gate.beginView();
		expect(gate.isCurrentView(view)).toBe(true);
		gate.invalidate();
		expect(gate.isCurrentView(view)).toBe(false);
	});

	it('keeps a late 401 from an old view from touching a new session', () => {
		const gate = createRequestGate();
		const oldView = gate.beginView();
		const oldStar = gate.token();
		gate.invalidate();
		const newStar = gate.token();
		expect(gate.isCurrent(newStar)).toBe(true);
		expect(gate.isCurrentView(oldView)).toBe(false);
		expect(gate.isCurrent(oldStar)).toBe(false);
	});

	it('lets a second View click win over a slower first one', () => {
		const gate = createRequestGate();
		const first = gate.beginView();
		const second = gate.beginView();
		expect(gate.isCurrentView(first)).toBe(false);
		expect(gate.isCurrentView(second)).toBe(true);
	});

	it('rejects late download, star and delete answers after Lock', () => {
		const gate = createRequestGate();
		const download = gate.token();
		const star = gate.token();
		const remove = gate.token();
		gate.invalidate();
		expect(gate.isCurrent(download)).toBe(false);
		expect(gate.isCurrent(star)).toBe(false);
		expect(gate.isCurrent(remove)).toBe(false);
	});
});
