import { authorized } from './shared.js';
import { mount } from './library.js';

const root = document.querySelector('#app');
if (authorized) {
  await mount(root);
} else {
  root.className = 'launch';
  root.textContent = 'Open the private link printed by soundskip-proxy web in your terminal.';
}
