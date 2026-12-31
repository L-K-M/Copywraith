export interface OperationToken {
	readonly generation: number;
}

export interface ViewToken extends OperationToken {
	readonly requestId: number;
}

/**
 * Tracks which session and which detail request an async answer belongs to.
 * Locking or expiring the session invalidates every token handed out before,
 * and starting a new detail view invalidates earlier detail views.
 */
export interface RequestGate {
	readonly generation: number;
	invalidate(): void;
	token(): OperationToken;
	isCurrent(token: OperationToken): boolean;
	beginView(): ViewToken;
	isCurrentView(token: ViewToken): boolean;
}

export function createRequestGate(): RequestGate {
	let generation = 0;
	let viewRequestId = 0;

	return {
		get generation() {
			return generation;
		},
		invalidate() {
			generation += 1;
			viewRequestId += 1;
		},
		token() {
			return { generation };
		},
		isCurrent(token: OperationToken) {
			return token.generation === generation;
		},
		beginView() {
			viewRequestId += 1;
			return { generation, requestId: viewRequestId };
		},
		isCurrentView(token: ViewToken) {
			return token.generation === generation && token.requestId === viewRequestId;
		}
	};
}
