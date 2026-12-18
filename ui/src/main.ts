import { mount } from "svelte";
import "../../design/ui-kit/tokens.css";
import "../../design/ui-kit/components.css";
import "./app.css";
import { installFrost } from "./lib/theme";
import App from "./App.svelte";

installFrost();
export default mount(App, { target: document.getElementById("app")! });
