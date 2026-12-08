// A missing row fails the test instead of trapping the whole test host.
extension Array {
    func element(at index: Int) -> Element? {
        indices.contains(index) ? self[index] : nil
    }
}
