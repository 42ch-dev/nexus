import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import '@testing-library/jest-dom/vitest';

import { Button } from './button';

describe('Button', () => {











  it('renders as a <button> element by default', () => {
    render(<Button>Click</Button>);
    const el = screen.getByRole('button', { name: 'Click' });
    expect(el.tagName).toBe('BUTTON');
    expect(el).toBeEnabled();
  });

  it('applies the token-backed primary rest/hover/active recipe', () => {
    render(<Button variant="primary">Click</Button>);
    const btn = screen.getByRole('button', { name: 'Click' });
    expect(btn.tagName).toBe('BUTTON');
    expect(btn).toBeEnabled();
    expect(btn).toHaveClass(
      'bg-blue-700',
      'text-brand-white',
      'hover:bg-blue-800',
      'active:bg-blue-900',
      'dark:text-brand-deep-blue',
    );
  });

  it('delegates to child element when asChild is true', () => {
    render(
      <Button asChild>
        <a href="/settings">Settings</a>
      </Button>,
    );
    const link = screen.getByRole('link', { name: 'Settings' });
    expect(link).toBeInTheDocument();
    expect(link.tagName).toBe('A');
    expect(link).toHaveAttribute('href', '/settings');
  });


  it('exposes the native disabled state', () => {
    render(<Button disabled>Blocked</Button>);
    expect(screen.getByRole('button', { name: 'Blocked' })).toBeDisabled();
  });


  it('merges custom className with variant classes', () => {
    render(
      <Button variant="primary" className="custom-extra">
        Styled
      </Button>,
    );
    const btn = screen.getByRole('button', { name: 'Styled' });
    expect(btn).toHaveClass('custom-extra');
  });


  it('passes the ref to the underlying button element', () => {
    let ref: HTMLButtonElement | null = null;
    const setRef = (el: HTMLButtonElement | null) => {
      ref = el;
    };
    render(<Button ref={setRef}>Ref</Button>);
    expect(ref).not.toBeNull();
    expect(ref!).toHaveProperty('tagName', 'BUTTON');
  });
});
