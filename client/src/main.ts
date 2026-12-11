import './theme.css';
import './style.css';
import { renderApp } from './lib';

const root = document.querySelector<HTMLDivElement>('#app');
if (root) {
  renderApp(root);
}
