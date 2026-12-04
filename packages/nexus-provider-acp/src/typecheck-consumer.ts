import type { ProviderCallbacks } from './index.js';
import { createAcpProvider } from './index.js';

const provider: ProviderCallbacks = createAcpProvider();

export type ProviderCallbackSurface = {
  call: typeof provider.call;
  next: typeof provider.next;
};
