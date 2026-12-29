import DsaSettingsCore
import SwiftUI

/// The alternative stores item, under Google Play: one row for each store with its plain name
/// (no logo, as each name is its owner's trademark), where it stands, and Install or Open.
/// Where the organization's policy does not allow the alternative stores and microG, no Install
/// button moves and the item says who decided it; a store already installed still opens.
struct StoresSection: View {
    @ObservedObject var vm: StoresViewModel
    /// Whether the organization's policy lets the alternative stores and microG be installed.
    var allowed = true

    var body: some View {
        Section(heading: T("AltStoresHeader.Text")) {
            Note(text: T("AltStoresCard.Description"))
            if !allowed {
                ManagedNote(detail: T("AltStoresNotAllowed.Text"))
            }
            ForEach(vm.stores, id: \.id) { store in
                if !vm.offersInstall(store) {
                    ButtonRow(title: store.name, detail: vm.status(store), action: T("AltStoreOpenButton.Content"),
                              enabled: vm.canOpen(store)) {
                        Task { await vm.open(store.id) }
                    }
                } else {
                    ButtonRow(title: store.name, detail: vm.status(store, allowed: allowed),
                              action: T("AltStoreInstallButton.Content"),
                              enabled: vm.canInstall(store, allowed: allowed), busy: vm.installing == store.id) {
                        Task { await vm.install(store.id, allowed: allowed) }
                    }
                }
            }
        }
        .task { await vm.load() }
    }
}
