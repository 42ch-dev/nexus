import { logoVariants, type LogoVariantName } from '../tokens';

/** Backward-compatible alias for the canonical logo variant name. */
export type Variant = LogoVariantName;

/** Backward-compatible alias; canonical definition lives in {@link ../tokens}. */
export { logoVariants as VARIANT_FILENAMES };

export interface NexusLogoProps {
  /** Which brand variant to render (mark or wordmark). */
  variant: Variant;
  /** Consumer-resolved SVG URL. */
  src: string;
  /** Accessible label. Defaults to the product name. */
  label?: string;
  className?: string;
  size?: number;
  /** When false, prevents native browser image drag (e.g. titlebar chrome). */
  draggable?: boolean;
}

export function NexusLogo({
  variant,
  src,
  label = 'Nexus',
  className,
  size = 32,
  draggable,
}: NexusLogoProps) {
  void variant;

  return (
    <img
      src={src}
      alt={label}
      height={size}
      decoding="async"
      draggable={draggable}
      className={className}
      style={{ width: 'auto', height: size }}
    />
  );
}
