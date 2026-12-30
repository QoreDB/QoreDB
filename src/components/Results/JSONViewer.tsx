// SPDX-License-Identifier: Apache-2.0

import { ChevronDown, ChevronRight } from 'lucide-react';
import { type KeyboardEvent, useState } from 'react';
import { exactIntText, isExactInt } from '@/lib/query/exactInt';

const CHILD_LIMIT = 100;

function handleToggleKeyDown(e: KeyboardEvent, toggle: () => void) {
  if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault();
    toggle();
  }
}

interface JSONViewerProps {
  data: unknown;
  initialExpanded?: boolean;
  maxDepth?: number;
}

export function JSONViewer({ data, initialExpanded = true, maxDepth = 5 }: JSONViewerProps) {
  return (
    <div className="font-mono text-sm leading-6 overflow-auto p-4 bg-background h-full text-foreground/90">
      <JSONNode value={data} depth={0} initialExpanded={initialExpanded} maxDepth={maxDepth} />
    </div>
  );
}

interface JSONNodeProps {
  value: unknown;
  keyName?: string;
  depth: number;
  initialExpanded: boolean;
  maxDepth: number;
}

function JSONNode({ value, keyName, depth, initialExpanded, maxDepth }: JSONNodeProps) {
  const [expanded, setExpanded] = useState(initialExpanded && depth < 2);
  const [childLimit, setChildLimit] = useState(CHILD_LIMIT);

  const indent = { paddingLeft: `${depth * 1.25}rem` };
  const childIndent = { paddingLeft: `${(depth + 1) * 1.25}rem` };

  if (value === null) {
    return (
      <div className="flex" style={indent}>
        {keyName && <span className="text-muted-foreground mr-1">"{keyName}": </span>}
        <span className="text-muted-foreground/70 italic">null</span>
      </div>
    );
  }

  if (typeof value === 'boolean') {
    return (
      <div className="flex" style={indent}>
        {keyName && <span className="text-muted-foreground mr-1">"{keyName}": </span>}
        <span className="text-accent">{value ? 'true' : 'false'}</span>
      </div>
    );
  }

  if (typeof value === 'number' || isExactInt(value)) {
    return (
      <div className="flex" style={indent}>
        {keyName && <span className="text-muted-foreground mr-1">"{keyName}": </span>}
        <span className="text-blue-500 dark:text-blue-400">
          {isExactInt(value) ? exactIntText(value) : value}
        </span>
      </div>
    );
  }

  if (typeof value === 'string') {
    return (
      <div className="flex" style={indent}>
        {keyName && <span className="text-muted-foreground mr-1">"{keyName}": </span>}
        <span className="text-success text-opacity-90">"{value}"</span>
      </div>
    );
  }

  if (Array.isArray(value)) {
    if (depth >= maxDepth) {
      return (
        <div className="flex" style={indent}>
          {keyName && <span className="text-muted-foreground mr-1">"{keyName}": </span>}
          <span className="text-muted-foreground">[...{value.length} items]</span>
        </div>
      );
    }

    return (
      <div className="flex flex-col">
        <div
          role="button"
          tabIndex={0}
          aria-expanded={expanded}
          aria-label={
            keyName ? `${keyName}: array (${value.length} items)` : `array (${value.length} items)`
          }
          className="flex items-center cursor-pointer hover:bg-muted/20 rounded px-1 -ml-1 select-none"
          style={indent}
          onClick={() => setExpanded(!expanded)}
          onKeyDown={e => handleToggleKeyDown(e, () => setExpanded(!expanded))}
        >
          <span className="text-muted-foreground mr-1 w-4 flex justify-center">
            {expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
          </span>
          {keyName && <span className="text-muted-foreground mr-1">"{keyName}": </span>}
          <span className="text-foreground">[</span>
          {!expanded && <span className="text-muted-foreground ml-1">...{value.length} items</span>}
          {!expanded && <span className="text-foreground ml-1">]</span>}
        </div>
        {expanded && (
          <div className="flex flex-col">
            {value.slice(0, childLimit).map((item, i) => (
              <JSONNode
                key={i}
                value={item}
                depth={depth + 1}
                initialExpanded={initialExpanded}
                maxDepth={maxDepth}
              />
            ))}
            {value.length > childLimit && (
              <button
                type="button"
                onClick={() => setChildLimit(c => c + CHILD_LIMIT)}
                className="flex text-left text-muted-foreground hover:text-foreground italic"
                style={childIndent}
              >
                … {value.length - childLimit} more
              </button>
            )}
            <div className="flex" style={indent}>
              <span className="ml-5 text-foreground">]</span>
            </div>
          </div>
        )}
      </div>
    );
  }

  if (typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>);

    if (depth >= maxDepth) {
      return (
        <div className="flex" style={indent}>
          {keyName && <span className="text-muted-foreground mr-1">"{keyName}": </span>}
          <span className="text-muted-foreground">{'{...}'}</span>
        </div>
      );
    }

    return (
      <div className="flex flex-col">
        <div
          role="button"
          tabIndex={0}
          aria-expanded={expanded}
          aria-label={
            keyName
              ? `${keyName}: object (${entries.length} keys)`
              : `object (${entries.length} keys)`
          }
          className="flex items-center cursor-pointer hover:bg-muted/20 rounded px-1 -ml-1 select-none"
          style={indent}
          onClick={() => setExpanded(!expanded)}
          onKeyDown={e => handleToggleKeyDown(e, () => setExpanded(!expanded))}
        >
          <span className="text-muted-foreground mr-1 w-4 flex justify-center">
            {expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
          </span>
          {keyName && <span className="text-muted-foreground mr-1">"{keyName}": </span>}
          <span className="text-foreground">{'{'}</span>
          {!expanded && (
            <span className="text-muted-foreground ml-1">...{entries.length} keys</span>
          )}
          {!expanded && <span className="text-foreground ml-1">{'}'}</span>}
        </div>
        {expanded && (
          <div className="flex flex-col">
            {entries.slice(0, childLimit).map(([k, v]) => (
              <JSONNode
                key={k}
                keyName={k}
                value={v}
                depth={depth + 1}
                initialExpanded={initialExpanded}
                maxDepth={maxDepth}
              />
            ))}
            {entries.length > childLimit && (
              <button
                type="button"
                onClick={() => setChildLimit(c => c + CHILD_LIMIT)}
                className="flex text-left text-muted-foreground hover:text-foreground italic"
                style={childIndent}
              >
                … {entries.length - childLimit} more
              </button>
            )}
            <div className="flex" style={indent}>
              <span className="ml-5 text-foreground">{'}'}</span>
            </div>
          </div>
        )}
      </div>
    );
  }

  return (
    <div className="flex" style={indent}>
      {String(value)}
    </div>
  );
}
