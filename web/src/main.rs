mod api;
mod models;
mod pages;
mod views;

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(views::app);
}
